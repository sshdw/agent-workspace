//! Search uses the ordinary bound page and re-runs its exact projection at handoff.
//! Each kind has its own visibility set: a project task grant is not a knowledge grant.
use super::*;

const TASK: usize = 0;
const KNOWLEDGE: usize = 1;
const ARTIFACT: usize = 2;

pub(super) struct Projects {
    workspace: Uuid,
    pub(super) by_kind: [Vec<Uuid>; 3],
}

pub(super) struct Filter<'a> {
    pub(super) project: Option<Uuid>,
    pub(super) query: &'a str,
    pub(super) kind: Option<&'a str>,
}

fn wanted(kind: Option<&str>) -> [bool; 3] {
    [
        kind.is_none_or(|k| k == "task"),
        kind.is_none_or(|k| {
            k == "knowledge" || (k != "artifact" && aw_domain::knowledge::parse_kind(k).is_some())
        }),
        kind.is_none_or(|k| k == "artifact"),
    ]
}

impl Projects {
    pub(super) fn new(workspace: Uuid) -> Self {
        Self {
            workspace,
            by_kind: Default::default(),
        }
    }

    pub(super) async fn admit(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        access: &Access,
        project: Uuid,
        kind: Option<&str>,
        at: OffsetDateTime,
        deadline: &mut OffsetDateTime,
    ) -> Result<bool, TaskFailure> {
        let enabled = wanted(kind);
        let mut any = false;
        for (i, action) in [
            Action::TasksRead,
            Action::KnowledgeRead,
            Action::ArtifactsRead,
        ]
        .into_iter()
        .enumerate()
        {
            if !enabled[i] || !access.allows(action) {
                continue;
            }
            match disclosure::gate_project_actions(
                tx,
                access,
                self.workspace,
                project,
                &[action],
                at,
                deadline,
            )
            .await
            {
                Ok(()) => {
                    self.by_kind[i].push(project);
                    any = true;
                }
                Err(TaskFailure::NotFound | TaskFailure::PermissionDenied) => (),
                Err(error) => return Err(error),
            }
        }
        Ok(any)
    }

    pub(super) fn retain(&mut self, allowed: impl Fn(&Uuid) -> bool) {
        for ids in &mut self.by_kind {
            ids.retain(&allowed);
        }
    }
}

fn literal_contains(query: &str) -> String {
    let mut pattern = String::from("%");
    for c in query.chars() {
        if matches!(c, '%' | '_' | '!') {
            pattern.push('!');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

pub(super) async fn hits(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    projects: &Projects,
    access: &Access,
    filter: Filter<'_>,
) -> Result<String, TaskFailure> {
    let Filter {
        project,
        query,
        kind,
    } = filter;
    let enabled = wanted(kind);
    let knowledge_kind = kind.filter(|k| aw_domain::knowledge::parse_kind(k).is_some());
    // Rank only authorized rows. An exact title precedes a title match, then a
    // content match. Equal scores order by object ID, with kind as a stable
    // tie breaker for the same UUID in different tables.
    let rows = sqlx::query(
        "WITH knowledge AS (
            SELECT DISTINCT ON (i.knowledge_id) i.knowledge_id AS id, i.project_id AS project,
                   i.revision, v.title, v.content
            FROM aw.knowledge_items i JOIN aw.knowledge_versions v USING (workspace_id, knowledge_id)
            WHERE i.workspace_id = $1 AND i.archived_at IS NULL
              AND (i.project_id = ANY($3) OR ($5 AND i.project_id IS NULL))
              AND ($7::text IS NULL OR i.kind = $7)
              AND (v.title ILIKE $8 ESCAPE '!' OR v.content ILIKE $8 ESCAPE '!')
            ORDER BY i.knowledge_id, (v.state = 'active') DESC, v.version DESC
         ), matches AS (
            SELECT 'task' AS kind, 0 AS kind_order, t.task_id AS id, t.project_id AS project, t.revision,
                   t.title, NULL::text AS content
            FROM aw.tasks t WHERE t.workspace_id = $1 AND t.project_id = ANY($2)
              AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
              AND (t.title ILIKE $8 ESCAPE '!' OR t.description ILIKE $8 ESCAPE '!')
            UNION ALL
            SELECT 'knowledge', 1, id, project, revision, title, content FROM knowledge
            UNION ALL
            SELECT 'artifact', 2, a.artifact_id, a.project_id, a.revision, a.name, NULL::text
            FROM aw.artifacts a WHERE a.workspace_id = $1 AND a.archived_at IS NULL
              AND (a.project_id = ANY($4) OR ($6 AND a.project_id IS NULL))
              AND a.name ILIKE $8 ESCAPE '!'
         ), ranked AS (
            SELECT *, (CASE WHEN lower(title) = lower($9) THEN 0
                       WHEN title ILIKE $8 ESCAPE '!' THEN 1 ELSE 2 END)::bigint AS rank FROM matches
         )
         SELECT kind, kind_order, id, project, revision, left(title, 200) AS title, left(content, 500) AS snippet, rank
         FROM ranked WHERE $10::bigint IS NULL OR (rank, id, kind_order) > ($10, $11, $12)
         ORDER BY rank, id, kind_order LIMIT $13"
    )
    .bind(page.workspace).bind(&projects.by_kind[TASK]).bind(&projects.by_kind[KNOWLEDGE]).bind(&projects.by_kind[ARTIFACT])
    .bind(
        project.is_none()
            && enabled[KNOWLEDGE]
            && disclosure::evaluate_workspace_visibility(access, &[Action::KnowledgeRead])
                == Gate::Allowed,
    )
    .bind(
        project.is_none()
            && enabled[ARTIFACT]
            && disclosure::evaluate_workspace_visibility(access, &[Action::ArtifactsRead])
                == Gate::Allowed,
    )
    .bind(knowledge_kind).bind(literal_contains(query)).bind(query)
    .bind(after.as_ref().map(|k| k.0)).bind(after.as_ref().map(|k| k.2))
    .bind(after.as_ref().map(|k| k.1.unix_timestamp() as i32)).bind(page.limit + 1)
    .fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        if items.len() == page.limit as usize {
            return Ok(page.finish(items, last.as_ref()));
        }
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let mut reference = json!({"kind": row.try_get::<String,_>("kind").map_err(unavailable)?,
            "id": id, "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string()});
        if let Some(project) = row
            .try_get::<Option<Uuid>, _>("project")
            .map_err(unavailable)?
        {
            reference["project_id"] = json!(project);
        }
        let mut hit = json!({"ref": reference, "title": row.try_get::<String,_>("title").map_err(unavailable)?});
        if let Some(snippet) = row
            .try_get::<Option<String>, _>("snippet")
            .map_err(unavailable)?
            .filter(|s| !s.is_empty())
        {
            hit["snippet"] = json!(snippet);
        }
        let kind_order = row.try_get::<i32, _>("kind_order").map_err(unavailable)?;
        // The existing collection cursor has a signed integer, timestamp and UUID.
        // Encode the immutable kind tie breaker in its timestamp slot for search only.
        last = Some(Key(
            row.try_get("rank").map_err(unavailable)?,
            OffsetDateTime::UNIX_EPOCH + Duration::seconds(i64::from(kind_order)),
            id,
        ));
        items.push(hit);
    }
    Ok(page.finish(items, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::disclosure::{
        ProjectGrantRecord, ProjectVisibility, evaluate_scope_visibility,
    };
    use aw_domain::workspace::Role;

    struct SearchCandidate {
        kind_order: i32,
        action: Action,
        id: Uuid,
        project: Option<ProjectVisibility>,
        title: &'static str,
        content: Option<&'static str>,
    }

    fn rank_of(query: &str, title: &str) -> i64 {
        let needle = query.to_ascii_lowercase();
        let lower_title = title.to_ascii_lowercase();
        if lower_title == needle {
            0
        } else if lower_title.contains(&needle) {
            1
        } else {
            2
        }
    }

    fn authorized_ranked_page(
        actor: &Access,
        grants: &[ProjectGrantRecord],
        at: OffsetDateTime,
        query: &str,
        limit: usize,
        candidates: &[SearchCandidate],
    ) -> (Vec<(i64, Uuid, i32)>, bool) {
        let needle = query.to_ascii_lowercase();
        let mut visible: Vec<(i64, Uuid, i32)> = candidates
            .iter()
            .filter(|candidate| {
                evaluate_scope_visibility(candidate.project, actor, &[candidate.action], grants, at)
                    .gate
                    == Gate::Allowed
            })
            .filter(|candidate| {
                candidate.title.to_ascii_lowercase().contains(&needle)
                    || candidate
                        .content
                        .is_some_and(|body| body.to_ascii_lowercase().contains(&needle))
            })
            .map(|candidate| {
                (
                    rank_of(query, candidate.title),
                    candidate.id,
                    candidate.kind_order,
                )
            })
            .collect();
        visible.sort();
        let has_more = visible.len() > limit;
        visible.truncate(limit);
        (visible, has_more)
    }

    #[test]
    fn canonical_kinds_and_existing_knowledge_subtypes_do_not_cross() {
        assert_eq!(wanted(None), [true, true, true]);
        assert_eq!(wanted(Some("task")), [true, false, false]);
        assert_eq!(wanted(Some("artifact")), [false, false, true]);
        assert_eq!(wanted(Some("note")), [false, true, false]);
        assert_eq!(literal_contains("100%_!"), "%100!%!_!!%");
    }

    #[test]
    fn hidden_higher_ranked_hit_does_not_affect_visible_rank_count_or_order() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(30);
        let owner_id = Uuid::from_u128(1);
        let agent_id = Uuid::from_u128(2);
        let actor = Access {
            principal_id: agent_id,
            kind: PrincipalKind::Agent,
            class: ProofClass::Bearer,
            role: None,
            owner_role: Some(Role::Member),
            owner_principal_id: Some(owner_id),
            scopes: vec![
                "workspace.read".to_owned(),
                "knowledge.read".to_owned(),
                "artifacts.read".to_owned(),
                "tasks.read".to_owned(),
            ],
            token_id: Some(Uuid::from_u128(3)),
            user_id: None,
            web_session_id: None,
            request_id: None,
        };
        let hidden_exact_id = Uuid::from_u128(10);
        let visible_title_id = Uuid::from_u128(20);
        let visible_body_id = Uuid::from_u128(30);
        let visible_only = vec![
            SearchCandidate {
                kind_order: 1,
                action: Action::KnowledgeRead,
                id: visible_title_id,
                project: Some(ProjectVisibility::Workspace),
                title: "alpha runbook guide",
                content: None,
            },
            SearchCandidate {
                kind_order: 1,
                action: Action::KnowledgeRead,
                id: visible_body_id,
                project: None,
                title: "general notes",
                content: Some("mentions alpha in content"),
            },
        ];
        let mut with_hidden_exact = vec![SearchCandidate {
            kind_order: 1,
            action: Action::KnowledgeRead,
            id: hidden_exact_id,
            project: Some(ProjectVisibility::Restricted),
            title: "alpha",
            content: Some("alpha"),
        }];
        with_hidden_exact.extend(visible_only.iter().map(|c| SearchCandidate {
            kind_order: c.kind_order,
            action: c.action,
            id: c.id,
            project: c.project,
            title: c.title,
            content: c.content,
        }));

        let owner_only = vec![ProjectGrantRecord {
            principal_id: owner_id,
            permission_scope: json!({ "scopes": ["projects.read"] }),
            parent_grant_id: None,
            revoked: false,
            expires_at: None,
        }];
        let agent_only = vec![ProjectGrantRecord {
            principal_id: agent_id,
            permission_scope: json!({ "scopes": ["knowledge.read"] }),
            parent_grant_id: None,
            revoked: false,
            expires_at: None,
        }];

        // With neither, owner-only, or agent-only grant on the restricted project,
        // the hidden rank-0 exact match must not affect rank, count, order, or overflow.
        let baseline = authorized_ranked_page(&actor, &[], now, "alpha", 1, &visible_only);
        assert_eq!(baseline, (vec![(1, visible_title_id, 1)], true));
        for grants in [&[][..], &owner_only[..], &agent_only[..]] {
            assert_eq!(
                authorized_ranked_page(&actor, grants, now, "alpha", 1, &with_hidden_exact),
                baseline
            );
            assert_eq!(
                authorized_ranked_page(&actor, grants, now, "alpha", 10, &with_hidden_exact),
                (
                    vec![(1, visible_title_id, 1), (2, visible_body_id, 1)],
                    false
                )
            );
        }

        // Only when BOTH owner and agent hold direct grants does the exact hit rank first.
        let both = [owner_only, agent_only].concat();
        assert_eq!(
            authorized_ranked_page(&actor, &both, now, "alpha", 10, &with_hidden_exact),
            (
                vec![
                    (0, hidden_exact_id, 1),
                    (1, visible_title_id, 1),
                    (2, visible_body_id, 1),
                ],
                false
            )
        );
    }
}
