//! Operator-visible dead-letter queue projection with fail-closed concealment
//! and scoped keyset pagination (`ORDER BY recorded_at DESC, dead_letter_id ASC`).

use std::collections::BTreeSet;

use aw_application::access::{self, AuditAccess};
use aw_domain::identity::CredentialClass;
use sqlx::postgres::PgRow;

use super::*;
use crate::task::disclosure::ProjectVisibility;

const ENTITY_TYPES: &[&str] = &[
    "workspace",
    "membership",
    "invitation",
    "group",
    "project",
    "repository",
    "agent",
    "session",
    "task",
    "lease",
    "resource_lock",
    "conflict",
    "checkpoint",
    "recovery",
    "result",
    "review",
    "message",
    "inbox_item",
    "subscription",
    "knowledge",
    "folder",
    "artifact",
    "git_link",
    "external_operation",
    "quota_pool",
    "quota_observation",
    "budget",
    "integration",
    "control",
    "credential",
    "audit",
];

#[derive(Clone, Debug)]
struct ProjectCandidate {
    project_id: Uuid,
    visibility: ProjectVisibility,
}

#[derive(Clone, Debug)]
struct GrantRow {
    project_id: Uuid,
    permission_scope: Value,
    parent_grant_id: Option<Uuid>,
    expires_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AuditScope {
    mode: AuditAccess,
    allow_workspace_level: bool,
    visible_projects: Vec<Uuid>,
    tightened_deadline: Option<OffsetDateTime>,
}

#[derive(Clone, Debug)]
struct DeadLetterRecord {
    dead_letter_id: Uuid,
    revision: i64,
    event_id: Uuid,
    project_id: Option<Uuid>,
    target_type: Option<String>,
    target_id: Option<Uuid>,
    target_project_id: Option<Uuid>,
    attempts: i32,
    safe_reason: String,
    recorded_at: OffsetDateTime,
    status: String,
}

fn is_valid_entity_type(kind: &str) -> bool {
    ENTITY_TYPES.contains(&kind)
}

fn is_valid_status(status: &str) -> bool {
    matches!(status, "dead" | "redrive_queued" | "resolved")
}

fn longest_expiry(
    current: Option<Option<OffsetDateTime>>,
    next: Option<OffsetDateTime>,
) -> Option<Option<OffsetDateTime>> {
    match (current, next) {
        (None, expiry) => Some(expiry),
        (Some(None), _) | (Some(_), None) => Some(None),
        (Some(Some(prev)), Some(expiry)) => Some(Some(prev.max(expiry))),
    }
}

fn tighten_deadline(
    current: Option<OffsetDateTime>,
    bound: Option<OffsetDateTime>,
) -> Option<OffsetDateTime> {
    match (current, bound) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (None, Some(b)) => Some(b),
        (existing, None) => existing,
    }
}

/// Resolve effective `listDeadLetters` visibility from the caller's role,
/// credential class/scopes, unarchived workspace projects, and active grants.
fn resolve_audit_scope(
    access: &Access,
    candidates: &[ProjectCandidate],
    grants: &[GrantRow],
    at: OffsetDateTime,
) -> Result<AuditScope, TaskFailure> {
    let mut unsupported = BTreeSet::new();
    for grant in grants {
        if grant.parent_grant_id.is_some() || !action_list_only(&grant.permission_scope) {
            unsupported.insert(grant.project_id);
        }
    }

    let mut designated_projects = Vec::new();
    let mut designated_expiries = Vec::new();
    let mut operator_expiries = Vec::new();

    for candidate in candidates {
        if unsupported.contains(&candidate.project_id) {
            continue;
        }
        let mut audit_expiry: Option<Option<OffsetDateTime>> = None;
        let mut operator_expiry: Option<Option<OffsetDateTime>> = None;
        for grant in grants {
            if grant.project_id != candidate.project_id
                || grant.parent_grant_id.is_some()
                || !action_list_only(&grant.permission_scope)
                || grant.expires_at.is_some_and(|expires| expires <= at)
            {
                continue;
            }
            let scopes = read_scopes(&grant.permission_scope);
            if access::grant_covers(&scopes, Action::AuditRead) {
                audit_expiry = longest_expiry(audit_expiry, grant.expires_at);
                operator_expiry = longest_expiry(operator_expiry, grant.expires_at);
            } else if access::grant_covers(&scopes, Action::ProjectsRead) {
                operator_expiry = longest_expiry(operator_expiry, grant.expires_at);
            }
        }
        if let Some(exp) = audit_expiry {
            designated_projects.push(candidate.project_id);
            designated_expiries.push((candidate.project_id, exp));
        }
        if let Some(exp) = operator_expiry {
            operator_expiries.push((candidate.project_id, exp));
        }
    }

    let class = match access.class {
        ProofClass::WebSession => CredentialClass::WebSession,
        ProofClass::Bearer => CredentialClass::Bearer,
    };
    let mode = access::audit_access(
        access.kind,
        class,
        access.role,
        &access.scopes,
        !designated_projects.is_empty(),
    );

    match mode {
        AuditAccess::Denied => Err(TaskFailure::PermissionDenied),
        AuditAccess::WorkspaceWide => {
            let mut visible_projects = Vec::new();
            let mut tightened = None;
            for candidate in candidates {
                if unsupported.contains(&candidate.project_id) {
                    continue;
                }
                match candidate.visibility {
                    ProjectVisibility::Workspace => visible_projects.push(candidate.project_id),
                    ProjectVisibility::Restricted => {
                        if let Some((_, exp)) = operator_expiries
                            .iter()
                            .find(|(id, _)| *id == candidate.project_id)
                        {
                            visible_projects.push(candidate.project_id);
                            tightened = tighten_deadline(tightened, *exp);
                        }
                    }
                    ProjectVisibility::Missing => {}
                }
            }
            Ok(AuditScope {
                mode,
                allow_workspace_level: true,
                visible_projects,
                tightened_deadline: tightened,
            })
        }
        AuditAccess::DesignatedProjects => {
            let mut tightened = None;
            for (_, exp) in &designated_expiries {
                tightened = tighten_deadline(tightened, *exp);
            }
            Ok(AuditScope {
                mode,
                allow_workspace_level: false,
                visible_projects: designated_projects,
                tightened_deadline: tightened,
            })
        }
    }
}

/// Serialize a verified dead-letter row into the strict `DeadLetter` contract DTO.
/// Never emits internal database columns or unknown properties.
fn dead_letter_document(row: DeadLetterRecord) -> Result<Value, TaskFailure> {
    if row.revision < 1 || row.attempts < 1 || !is_valid_status(&row.status) {
        return Err(TaskFailure::Unavailable);
    }
    let mut item = json!({
        "dead_letter_id": row.dead_letter_id,
        "revision": row.revision.to_string(),
        "event_id": row.event_id,
        "attempts": row.attempts,
        "safe_reason": row.safe_reason,
        "recorded_at": format_ts(row.recorded_at),
        "status": row.status,
    });
    if let Some(project_id) = row.project_id {
        item["project_id"] = json!(project_id);
    }
    match (row.target_type, row.target_id) {
        (Some(kind), Some(id)) => {
            if !is_valid_entity_type(&kind) {
                return Err(TaskFailure::Unavailable);
            }
            let mut target = json!({
                "kind": kind,
                "id": id,
            });
            if let Some(target_project_id) = row.target_project_id {
                target["project_id"] = json!(target_project_id);
            }
            item["target"] = target;
        }
        (None, None) => {}
        _ => return Err(TaskFailure::Unavailable),
    }
    Ok(item)
}

fn decode_row(row: &PgRow) -> Result<(Uuid, OffsetDateTime, Value), TaskFailure> {
    let dead_letter_id: Uuid = row.try_get("dead_letter_id").map_err(unavailable)?;
    let recorded_at: OffsetDateTime = row.try_get("recorded_at").map_err(unavailable)?;
    let record = DeadLetterRecord {
        dead_letter_id,
        revision: row.try_get("revision").map_err(unavailable)?,
        event_id: row.try_get("event_id").map_err(unavailable)?,
        project_id: row.try_get("project_id").map_err(unavailable)?,
        target_type: row.try_get("target_type").map_err(unavailable)?,
        target_id: row.try_get("target_id").map_err(unavailable)?,
        target_project_id: row.try_get("target_project_id").map_err(unavailable)?,
        attempts: row.try_get("attempts").map_err(unavailable)?,
        safe_reason: row.try_get("safe_reason").map_err(unavailable)?,
        recorded_at,
        status: row.try_get("status").map_err(unavailable)?,
    };
    let doc = dead_letter_document(record)?;
    Ok((dead_letter_id, recorded_at, doc))
}

pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    mut authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    if access.kind != PrincipalKind::Human {
        return Err(TaskFailure::PermissionDenied);
    }

    let grant_rows = sqlx::query(
        "SELECT project_id, grant_id, revision, permission_scope, expires_at, parent_grant_id
         FROM aw.project_grants
         WHERE workspace_id = $1 AND principal_id = $2
           AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > $3)
         ORDER BY project_id, grant_id",
    )
    .bind(page.workspace)
    .bind(access.principal_id)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;

    let mut grants = Vec::with_capacity(grant_rows.len());
    for row in grant_rows {
        let project_id: Uuid = row.try_get("project_id").map_err(unavailable)?;
        let grant_id: Uuid = row.try_get("grant_id").map_err(unavailable)?;
        let revision: i64 = row.try_get("revision").map_err(unavailable)?;
        let permission_scope: Value = row.try_get("permission_scope").map_err(unavailable)?;
        let expires_at: Option<OffsetDateTime> = row.try_get("expires_at").map_err(unavailable)?;
        let parent_grant_id: Option<Uuid> = row.try_get("parent_grant_id").map_err(unavailable)?;
        authority.update(&fingerprint(
            "dead-letters-grant",
            &json!([
                project_id,
                grant_id,
                revision,
                permission_scope,
                expires_at.map(timestamp_micros),
                parent_grant_id,
            ]),
        )?);
        grants.push(GrantRow {
            project_id,
            permission_scope,
            parent_grant_id,
            expires_at,
        });
    }

    let project_rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id, visibility
         FROM aw.projects
         WHERE workspace_id = $1 AND archived_at IS NULL
         ORDER BY project_id",
    )
    .bind(page.workspace)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;

    let candidates: Vec<ProjectCandidate> = project_rows
        .into_iter()
        .map(|(project_id, visibility)| ProjectCandidate {
            project_id,
            visibility: match visibility.as_str() {
                "workspace" => ProjectVisibility::Workspace,
                "restricted" => ProjectVisibility::Restricted,
                _ => ProjectVisibility::Missing,
            },
        })
        .collect();

    let scope = resolve_audit_scope(access, &candidates, &grants, at)?;
    if let Some(tightened) = scope.tightened_deadline {
        *deadline = (*deadline).min(tightened);
    }

    let groups: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.group_id
         FROM aw.workspace_group_members m
         JOIN aw.workspace_groups g USING (workspace_id, group_id)
         WHERE m.workspace_id = $1 AND m.principal_id = $2 AND g.archived_at IS NULL
         ORDER BY m.group_id",
    )
    .bind(page.workspace)
    .bind(access.principal_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;

    authority.update(&fingerprint(
        "dead-letters-scope",
        &json!([
            matches!(scope.mode, AuditAccess::WorkspaceWide),
            scope.allow_workspace_level,
            scope.visible_projects,
            groups,
        ]),
    )?);

    let bound = BoundPage {
        workspace: page.workspace,
        limit: page.limit,
        signer: &page.signer,
        scope: authority.finalize().into_bytes().into(),
    };
    let after = page
        .cursor
        .as_deref()
        .map(|raw| bound.decode(raw))
        .transpose()?;
    let until = cursor_until(after.as_ref(), page.agent_cursor_until, at)?;
    *deadline = (*deadline).min(until);

    let rows = sqlx::query(DEAD_LETTERS)
        .bind(bound.workspace)
        .bind(access.principal_id)
        .bind(scope.allow_workspace_level)
        .bind(&scope.visible_projects)
        .bind(&groups)
        .bind(after.as_ref().map(|key| key.1))
        .bind(after.as_ref().map(|key| key.2))
        .bind(bound.limit + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;

    let more = rows.len() > bound.limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(bound.limit as usize));
    let mut last = None;
    for row in rows.iter().take(bound.limit as usize) {
        let (id, recorded_at, item) = decode_row(row)?;
        last = Some(Key(timestamp_micros(until), recorded_at, id));
        items.push(item);
    }
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}

// Fail-closed visibility query applied strictly before LIMIT:
// - `dl.project_id` must be in visible_projects (or NULL only for workspace-wide operators)
// - `dl.target_project_id`, when present, must be in visible_projects
// - `dl.event_id`, if present in live `aw.outbox_events`, must be in visible_projects (or NULL for workspace-wide)
// - `dl.target_type`/`dl.target_id`, when present, must resolve to an active, unarchived,
//   unredacted, authorized canonical entity (unknown types or missing rows are omitted)
// - `dl.inbox_item_id`, when present, must resolve to an inbox item whose linked message,
//   target, and live outbox event are all visible to this caller (a compacted event without
//   a currently visible message or target is omitted)
// - `dl.external_operation_id`, when present, must resolve to an external operation whose
//   project, repository, project-repository link, and task (when set) are all unarchived
//   and visible to this caller
const DEAD_LETTERS: &str = "
WITH RECURSIVE visible_tasks AS (
    SELECT t.task_id, t.project_id
    FROM aw.tasks t
    WHERE t.workspace_id = $1
      AND t.archived_at IS NULL
      AND t.task_scope = '{}'::jsonb
      AND t.project_id = ANY($4)
), base_objects(kind, id, project_id) AS (
    SELECT 'workspace'::text, w.workspace_id, NULL::uuid
    FROM aw.workspaces w
    WHERE w.workspace_id = $1 AND w.archived_at IS NULL AND $3
    UNION ALL
    SELECT 'project'::text, p.project_id, p.project_id
    FROM aw.projects p
    WHERE p.workspace_id = $1 AND p.archived_at IS NULL AND p.project_id = ANY($4)
    UNION ALL
    SELECT 'task'::text, vt.task_id, vt.project_id
    FROM visible_tasks vt
), readable_objects AS (
    SELECT b.kind, b.id, b.project_id
    FROM base_objects b
    JOIN aw.workspace_objects o
      ON o.workspace_id = $1
     AND o.object_type = b.kind
     AND o.object_id = b.id
     AND o.archived_at IS NULL
     AND (o.project_id IS NOT DISTINCT FROM b.project_id OR (b.kind = 'project' AND o.project_id IS NULL))
), eligible_messages AS (
    SELECT m.message_id, m.parent_message_id, m.project_id
    FROM aw.messages m
    WHERE m.workspace_id = $1
      AND m.redacted_at IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM aw.workspace_objects o
          WHERE o.workspace_id = $1
            AND o.object_type = 'message'
            AND o.object_id = m.message_id
            AND o.archived_at IS NOT NULL
      )
      AND ((m.project_id IS NULL AND $3) OR m.project_id = ANY($4))
      AND (m.task_id IS NULL OR EXISTS (
          SELECT 1 FROM visible_tasks vt
          WHERE vt.task_id = m.task_id AND vt.project_id = m.project_id
      ))
      AND (
          (m.audience = 'scope' AND (m.project_id IS NOT NULL OR $3))
          OR (m.audience = 'addressed' AND (
              m.author_principal_id = $2
              OR EXISTS (
                  SELECT 1 FROM aw.message_recipients mr
                  WHERE mr.workspace_id = $1
                    AND mr.message_id = m.message_id
                    AND mr.recipient_principal_id = $2
              )
              OR EXISTS (
                  SELECT 1 FROM aw.message_group_recipient_snapshots ms
                  WHERE ms.workspace_id = $1
                    AND ms.message_id = m.message_id
                    AND ms.recipient_principal_id = $2
                    AND ms.group_id = ANY($5)
              )
          ))
      )
      AND NOT EXISTS (
          SELECT 1 FROM (
              SELECT target_type, target_id FROM aw.message_links
              WHERE workspace_id = $1 AND message_id = m.message_id
              UNION ALL
              SELECT target_type, target_id FROM aw.message_mentions
              WHERE workspace_id = $1 AND message_id = m.message_id
          ) l
          WHERE NOT EXISTS (
              SELECT 1 FROM readable_objects ro
              WHERE ro.kind = l.target_type AND ro.id = l.target_id
          )
      )
), visible_messages(message_id, project_id) AS (
    SELECT e.message_id, e.project_id
    FROM eligible_messages e
    WHERE e.parent_message_id IS NULL
    UNION
    SELECT e.message_id, e.project_id
    FROM eligible_messages e
    JOIN visible_messages p ON e.parent_message_id = p.message_id
), visible_external_ops AS (
    SELECT eo.external_operation_id, eo.project_id
    FROM aw.external_operations eo
    WHERE eo.workspace_id = $1
      AND ((eo.project_id IS NULL AND $3) OR eo.project_id = ANY($4))
      AND (eo.repository_id IS NULL OR EXISTS (
          SELECT 1 FROM aw.repositories r
          JOIN aw.project_repositories pr
            ON pr.workspace_id = r.workspace_id
           AND pr.project_id = eo.project_id
           AND pr.repository_id = r.repository_id
          WHERE r.workspace_id = $1
            AND r.repository_id = eo.repository_id
            AND r.archived_at IS NULL
            AND pr.archived_at IS NULL
      ))
      AND (eo.task_id IS NULL OR EXISTS (
          SELECT 1 FROM visible_tasks vt
          WHERE vt.task_id = eo.task_id
            AND (eo.project_id IS NULL OR vt.project_id = eo.project_id)
      ))
), visible_entities(kind, id, project_id) AS (
    SELECT 'workspace'::text, w.workspace_id, NULL::uuid
    FROM aw.workspaces w
    WHERE w.workspace_id = $1 AND w.archived_at IS NULL AND $3
    UNION ALL
    SELECT 'project'::text, p.project_id, p.project_id
    FROM aw.projects p
    WHERE p.workspace_id = $1 AND p.archived_at IS NULL AND p.project_id = ANY($4)
    UNION ALL
    SELECT 'task'::text, vt.task_id, vt.project_id
    FROM visible_tasks vt
    UNION ALL
    SELECT 'repository'::text, r.repository_id, pr.project_id
    FROM aw.repositories r
    JOIN aw.project_repositories pr
      ON pr.workspace_id = r.workspace_id AND pr.repository_id = r.repository_id
    WHERE r.workspace_id = $1
      AND r.archived_at IS NULL
      AND pr.archived_at IS NULL
      AND pr.project_id = ANY($4)
    UNION ALL
    SELECT 'message'::text, vm.message_id, vm.project_id
    FROM visible_messages vm
    UNION ALL
    SELECT 'artifact'::text, a.artifact_id, a.project_id
    FROM aw.artifacts a
    WHERE a.workspace_id = $1 AND a.archived_at IS NULL
      AND ((a.project_id IS NULL AND $3) OR a.project_id = ANY($4))
    UNION ALL
    SELECT 'folder'::text, f.folder_id, f.project_id
    FROM aw.folders f
    WHERE f.workspace_id = $1 AND f.archived_at IS NULL
      AND ((f.project_id IS NULL AND $3) OR f.project_id = ANY($4))
    UNION ALL
    SELECT 'knowledge'::text, k.knowledge_id, k.project_id
    FROM aw.knowledge_items k
    WHERE k.workspace_id = $1 AND k.archived_at IS NULL
      AND ((k.project_id IS NULL AND $3) OR k.project_id = ANY($4))
    UNION ALL
    SELECT 'external_operation'::text, veo.external_operation_id, veo.project_id
    FROM visible_external_ops veo
    UNION ALL
    SELECT 'checkpoint'::text, c.checkpoint_id, vt.project_id
    FROM aw.checkpoints c
    JOIN visible_tasks vt ON vt.task_id = c.task_id
    WHERE c.workspace_id = $1
    UNION ALL
    SELECT 'recovery'::text, rp.recovery_package_id, vt.project_id
    FROM aw.recovery_packages rp
    JOIN visible_tasks vt ON vt.task_id = rp.task_id
    WHERE rp.workspace_id = $1
    UNION ALL
    SELECT 'result'::text, tr.result_id, vt.project_id
    FROM aw.task_results tr
    JOIN visible_tasks vt ON vt.task_id = tr.task_id
    WHERE tr.workspace_id = $1
    UNION ALL
    SELECT 'review'::text, rv.review_id, vt.project_id
    FROM aw.reviews rv
    JOIN visible_tasks vt ON vt.task_id = rv.task_id
    WHERE rv.workspace_id = $1
    UNION ALL
    SELECT 'lease'::text, tl.lease_id, vt.project_id
    FROM aw.task_leases tl
    JOIN visible_tasks vt ON vt.task_id = tl.task_id
    WHERE tl.workspace_id = $1
    UNION ALL
    SELECT 'group'::text, g.group_id, NULL::uuid
    FROM aw.workspace_groups g
    WHERE g.workspace_id = $1 AND g.archived_at IS NULL AND $3
    UNION ALL
    SELECT 'agent'::text, ag.agent_id, NULL::uuid
    FROM aw.agents ag
    WHERE ag.workspace_id = $1 AND $3
    UNION ALL
    SELECT 'integration'::text, ig.integration_id, NULL::uuid
    FROM aw.integrations ig
    WHERE ig.workspace_id = $1 AND $3
    UNION ALL
    SELECT 'subscription'::text, s.subscription_id, NULL::uuid
    FROM aw.subscriptions s
    WHERE s.workspace_id = $1
      AND s.ended_at IS NULL
      AND ($3 OR s.subscriber_principal_id = $2)
      AND NOT EXISTS (
          SELECT 1 FROM aw.subscription_targets st
          WHERE st.workspace_id = $1
            AND st.subscription_id = s.subscription_id
            AND (
                st.path_filter IS NOT NULL
                OR (st.project_id IS NOT NULL AND NOT (st.project_id = ANY($4)))
                OR NOT EXISTS (
                    SELECT 1 FROM readable_objects ro
                    WHERE ro.kind = st.target_type
                      AND ro.id = st.target_id
                      AND (st.project_id IS NULL OR st.project_id = ro.project_id)
                )
            )
      )
), visible_inbox_items AS (
    SELECT ii.inbox_item_id
    FROM aw.inbox_items ii
    LEFT JOIN aw.outbox_events e
      ON e.workspace_id = ii.workspace_id AND e.event_id = ii.event_id
    WHERE ii.workspace_id = $1
      AND (ii.message_id IS NULL OR EXISTS (
          SELECT 1 FROM visible_messages vm WHERE vm.message_id = ii.message_id
      ))
      AND (ii.target_id IS NULL OR EXISTS (
          SELECT 1 FROM visible_entities ve
          WHERE ve.kind = ii.target_type AND ve.id = ii.target_id
      ))
      AND (
          ii.event_id IS NULL
          OR (
              e.event_id IS NOT NULL
              AND ((e.project_id IS NULL AND $3) OR e.project_id = ANY($4))
              AND EXISTS (
                  SELECT 1 FROM visible_entities ve
                  WHERE ve.kind = e.aggregate_type
                    AND ve.id = e.aggregate_id
                    AND (e.project_id IS NULL OR ve.project_id = e.project_id)
              )
          )
          OR (e.event_id IS NULL AND (ii.message_id IS NOT NULL OR ii.target_id IS NOT NULL))
      )
)
SELECT dl.dead_letter_id,
       dl.revision,
       dl.event_id,
       dl.project_id,
       dl.target_type,
       dl.target_id,
       dl.target_project_id,
       dl.attempts,
       dl.safe_reason,
       dl.recorded_at,
       dl.status
FROM aw.dead_letters dl
LEFT JOIN aw.outbox_events oe
  ON oe.workspace_id = dl.workspace_id AND oe.event_id = dl.event_id
WHERE dl.workspace_id = $1
  AND (
      $6::timestamptz IS NULL
      OR dl.recorded_at < $6
      OR (dl.recorded_at = $6 AND dl.dead_letter_id > $7)
  )
  AND ((dl.project_id IS NULL AND $3) OR dl.project_id = ANY($4))
  AND (dl.target_project_id IS NULL OR dl.target_project_id = ANY($4))
  AND (
      oe.event_id IS NULL
      OR (
          ((oe.project_id IS NULL AND $3) OR oe.project_id = ANY($4))
          AND (
              EXISTS (
                  SELECT 1 FROM visible_entities ve
                  WHERE ve.kind = oe.aggregate_type
                    AND ve.id = oe.aggregate_id
                    AND (oe.project_id IS NULL OR ve.project_id = oe.project_id)
              )
              OR (
                  oe.aggregate_type = 'inbox_item'
                  AND EXISTS (
                      SELECT 1 FROM visible_inbox_items vi
                      WHERE vi.inbox_item_id = oe.aggregate_id
                  )
              )
          )
      )
  )
  AND (
      dl.target_id IS NULL
      OR EXISTS (
          SELECT 1 FROM visible_entities ve
          WHERE ve.kind = dl.target_type
            AND ve.id = dl.target_id
            AND (dl.target_project_id IS NULL OR ve.project_id = dl.target_project_id)
      )
      OR (
          dl.target_type = 'inbox_item'
          AND EXISTS (
              SELECT 1 FROM visible_inbox_items vi
              WHERE vi.inbox_item_id = dl.target_id
          )
      )
  )
  AND (
      dl.inbox_item_id IS NULL
      OR EXISTS (
          SELECT 1 FROM visible_inbox_items vi
          WHERE vi.inbox_item_id = dl.inbox_item_id
      )
  )
  AND (
      dl.external_operation_id IS NULL
      OR EXISTS (
          SELECT 1 FROM visible_external_ops veo
          WHERE veo.external_operation_id = dl.external_operation_id
      )
  )
ORDER BY dl.recorded_at DESC, dl.dead_letter_id ASC
LIMIT $8";

#[cfg(test)]
mod tests {
    use super::*;
    use aw_domain::workspace::Role;
    use time::Duration;

    fn human(role: Role, class: ProofClass, scopes: &[&str]) -> Access {
        Access {
            principal_id: Uuid::from_u128(1),
            kind: PrincipalKind::Human,
            class,
            role: Some(role),
            owner_role: Some(role),
            owner_principal_id: None,
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            token_id: (class == ProofClass::Bearer).then_some(Uuid::from_u128(2)),
            user_id: Some(Uuid::from_u128(3)),
            web_session_id: (class == ProofClass::WebSession).then_some(Uuid::from_u128(4)),
        }
    }

    fn direct_grant(
        project_id: Uuid,
        scopes: &[&str],
        expires_at: Option<OffsetDateTime>,
    ) -> GrantRow {
        GrantRow {
            project_id,
            permission_scope: json!({ "scopes": scopes }),
            parent_grant_id: None,
            expires_at,
        }
    }

    #[test]
    fn resolve_audit_scope_enforces_workspace_and_designated_project_bounds() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::hours(10);
        let p_ws = Uuid::from_u128(100);
        let p_rest_allowed = Uuid::from_u128(101);
        let p_rest_hidden = Uuid::from_u128(102);
        let candidates = vec![
            ProjectCandidate {
                project_id: p_ws,
                visibility: ProjectVisibility::Workspace,
            },
            ProjectCandidate {
                project_id: p_rest_allowed,
                visibility: ProjectVisibility::Restricted,
            },
            ProjectCandidate {
                project_id: p_rest_hidden,
                visibility: ProjectVisibility::Restricted,
            },
        ];

        // Owner sees workspace-visible + granted restricted projects, never ungranted restricted.
        let owner = human(Role::Owner, ProofClass::WebSession, &[]);
        let exp = now + Duration::minutes(30);
        let grants = vec![direct_grant(p_rest_allowed, &["projects.read"], Some(exp))];
        let scope = resolve_audit_scope(&owner, &candidates, &grants, now).unwrap();
        assert_eq!(scope.mode, AuditAccess::WorkspaceWide);
        assert!(scope.allow_workspace_level);
        assert_eq!(scope.visible_projects, vec![p_ws, p_rest_allowed]);
        assert_eq!(scope.tightened_deadline, Some(exp));

        // Member with only projects.read or events.read is denied.
        let member = human(Role::Member, ProofClass::WebSession, &[]);
        let non_audit = vec![direct_grant(
            p_ws,
            &["projects.read", "projects.manage", "events.read"],
            None,
        )];
        assert_eq!(
            resolve_audit_scope(&member, &candidates, &non_audit, now),
            Err(TaskFailure::PermissionDenied)
        );

        // Member with structured or delegated audit.read grant is denied (fail closed).
        let bad_grants = vec![
            GrantRow {
                project_id: p_ws,
                permission_scope: json!({"scopes": ["audit.read"], "task_ids": []}),
                parent_grant_id: None,
                expires_at: None,
            },
            GrantRow {
                project_id: p_rest_allowed,
                permission_scope: json!({"scopes": ["audit.read"]}),
                parent_grant_id: Some(Uuid::from_u128(999)),
                expires_at: None,
            },
        ];
        assert_eq!(
            resolve_audit_scope(&member, &candidates, &bad_grants, now),
            Err(TaskFailure::PermissionDenied)
        );

        // Designated viewer sees ONLY granted audit projects and never workspace-level rows.
        let viewer = human(Role::Viewer, ProofClass::Bearer, &["audit.read"]);
        let audit_exp = now + Duration::minutes(20);
        let audit_grants = vec![
            direct_grant(p_rest_allowed, &["audit.read"], Some(audit_exp)),
            direct_grant(p_ws, &["projects.read"], None),
        ];
        let scope = resolve_audit_scope(&viewer, &candidates, &audit_grants, now).unwrap();
        assert_eq!(scope.mode, AuditAccess::DesignatedProjects);
        assert!(!scope.allow_workspace_level);
        assert_eq!(scope.visible_projects, vec![p_rest_allowed]);
        assert_eq!(scope.tightened_deadline, Some(audit_exp));
    }

    #[test]
    fn dead_letter_document_strictly_matches_contract_schema() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::hours(1);
        let dl_id = Uuid::from_u128(10);
        let ev_id = Uuid::from_u128(20);
        let pr_id = Uuid::from_u128(30);
        let tgt_id = Uuid::from_u128(40);

        let minimal = dead_letter_document(DeadLetterRecord {
            dead_letter_id: dl_id,
            revision: 7,
            event_id: ev_id,
            project_id: None,
            target_type: None,
            target_id: None,
            target_project_id: None,
            attempts: 3,
            safe_reason: "delivery failed".to_owned(),
            recorded_at: now,
            status: "dead".to_owned(),
        })
        .unwrap();
        let obj = minimal.as_object().unwrap();
        assert_eq!(obj.len(), 7);
        assert_eq!(obj["revision"], json!("7"));
        assert!(!obj.contains_key("project_id"));
        assert!(!obj.contains_key("target"));

        let full = dead_letter_document(DeadLetterRecord {
            dead_letter_id: dl_id,
            revision: 2,
            event_id: ev_id,
            project_id: Some(pr_id),
            target_type: Some("task".to_owned()),
            target_id: Some(tgt_id),
            target_project_id: Some(pr_id),
            attempts: 1,
            safe_reason: "retry queued".to_owned(),
            recorded_at: now,
            status: "redrive_queued".to_owned(),
        })
        .unwrap();
        let obj = full.as_object().unwrap();
        assert_eq!(obj.len(), 9);
        assert_eq!(obj["project_id"], json!(pr_id));
        assert_eq!(
            obj["target"],
            json!({"kind": "task", "id": tgt_id, "project_id": pr_id})
        );

        // Unknown entity type or invalid status fails closed.
        assert!(
            dead_letter_document(DeadLetterRecord {
                dead_letter_id: dl_id,
                revision: 1,
                event_id: ev_id,
                project_id: None,
                target_type: Some("unknown_entity".to_owned()),
                target_id: Some(tgt_id),
                target_project_id: None,
                attempts: 1,
                safe_reason: "bad".to_owned(),
                recorded_at: now,
                status: "dead".to_owned(),
            })
            .is_err()
        );
        assert!(
            dead_letter_document(DeadLetterRecord {
                dead_letter_id: dl_id,
                revision: 1,
                event_id: ev_id,
                project_id: None,
                target_type: None,
                target_id: None,
                target_project_id: None,
                attempts: 1,
                safe_reason: "bad".to_owned(),
                recorded_at: now,
                status: "bogus".to_owned(),
            })
            .is_err()
        );
    }

    #[test]
    fn bound_page_cursor_round_trips_and_rejects_tampering_or_scope_drift() {
        let signer = Hmac::<Sha256>::new_from_slice(&[7u8; 32]).unwrap();
        let bound_a = BoundPage {
            workspace: Uuid::from_u128(1),
            limit: 10,
            signer: &signer,
            scope: [1u8; 32],
        };
        let bound_b = BoundPage {
            workspace: Uuid::from_u128(1),
            limit: 10,
            signer: &signer,
            scope: [2u8; 32],
        };
        let now = OffsetDateTime::UNIX_EPOCH + Duration::hours(5);
        let until = now + Duration::minutes(15);
        let id = Uuid::from_u128(55);
        let cursor = bound_a.encode(&Key(timestamp_micros(until), now, id));

        let decoded = bound_a.decode(&cursor).unwrap();
        assert_eq!(decoded.0, timestamp_micros(until));
        assert_eq!(decoded.1, now);
        assert_eq!(decoded.2, id);
        assert_eq!(cursor_until(Some(&decoded), until, now).unwrap(), until);
        assert_eq!(
            cursor_until(Some(&decoded), until, until),
            Err(TaskFailure::Gone("cursor_expired"))
        );

        assert_eq!(
            bound_b.decode(&cursor).err(),
            Some(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        );
        assert_eq!(
            bound_a.decode("not-a-valid-cursor").err(),
            Some(TaskFailure::Cursor)
        );
    }
}
