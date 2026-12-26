//! The caller's own current subscriptions.
//!
//! An entry is disclosed whole or not at all. Only workspace, project and task
//! targets have a settled read rule here: any other kind, a `path_filter` (the
//! wire shape cannot carry it) or a `project_id` that disagrees with the target
//! omits the entry before the page limit.
use super::*;

pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    mut authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    let [projects, task_projects, ..] =
        communication::scopes(tx, page.workspace, access, at, deadline, &mut authority).await?;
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
    let until = after.as_ref().map_or(page.agent_cursor_until, |key| key.1);
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    *deadline = (*deadline).min(until);
    let rows: Vec<(Uuid, i64, String, Value, Vec<String>)> = sqlx::query_as(SUBSCRIPTIONS)
        .bind(bound.workspace)
        .bind(access.principal_id)
        .bind(access.allows(Action::WorkspaceRead))
        .bind(&projects)
        .bind(&task_projects)
        .bind(after.map(|key| key.2))
        .bind(bound.limit + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let more = rows.len() > bound.limit as usize;
    let mut last = None;
    let items = rows
        .into_iter()
        .take(bound.limit as usize)
        .map(|(id, revision, event_scope, targets, event_types)| {
            last = Some(Key(0, until, id));
            json!({"subscription_id": id, "revision": revision.to_string(),
                "targets": targets, "event_types": event_types, "event_scope": event_scope})
        })
        .collect();
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}

// The counts keep a row that no write path could have produced under the
// contract out of the response instead of emitting an invalid page.
const SUBSCRIPTIONS: &str = "
WITH entities(kind,id,project) AS (
    SELECT 'workspace'::text,$1::uuid,NULL::uuid WHERE $3
    UNION ALL SELECT 'project',p.project_id,p.project_id FROM aw.projects p
      WHERE p.workspace_id=$1 AND p.project_id=ANY($4) AND p.archived_at IS NULL
    UNION ALL SELECT 'task',t.task_id,t.project_id FROM aw.tasks t
      WHERE t.workspace_id=$1 AND t.project_id=ANY($5) AND t.archived_at IS NULL AND t.task_scope='{}'::jsonb
), readable AS (
    SELECT e.* FROM entities e JOIN aw.workspace_objects o ON o.workspace_id=$1 AND o.object_type=e.kind
      AND o.object_id=e.id AND o.archived_at IS NULL AND
      (o.project_id IS NOT DISTINCT FROM e.project OR (e.kind='project' AND o.project_id IS NULL))
)
SELECT s.subscription_id, s.revision::bigint, s.event_scope,
    (SELECT COALESCE(jsonb_agg(jsonb_strip_nulls(jsonb_build_object('kind',t.target_type,'id',t.target_id,
         'project_id',t.project_id,'revision',t.target_revision::text)) ORDER BY t.target_type,t.target_id),'[]')
     FROM aw.subscription_targets t
     WHERE t.workspace_id=$1 AND t.subscription_id=s.subscription_id),
    ARRAY(SELECT v.event_type FROM aw.subscription_event_types v
          WHERE v.workspace_id=$1 AND v.subscription_id=s.subscription_id ORDER BY v.event_type)
FROM aw.subscriptions s
WHERE s.workspace_id=$1 AND s.subscriber_principal_id=$2 AND s.ended_at IS NULL
  AND ($6::uuid IS NULL OR s.subscription_id>$6)
  AND NOT EXISTS (SELECT FROM aw.subscription_targets t
      WHERE t.workspace_id=$1 AND t.subscription_id=s.subscription_id
        AND (t.path_filter IS NOT NULL OR NOT EXISTS (SELECT FROM readable r
             WHERE r.kind=t.target_type AND r.id=t.target_id
               AND (t.project_id IS NULL OR t.project_id=r.project))))
  AND (SELECT count(*) FROM aw.subscription_targets t
       WHERE t.workspace_id=$1 AND t.subscription_id=s.subscription_id) <= 100
  AND (SELECT count(*) FROM aw.subscription_event_types v
       WHERE v.workspace_id=$1 AND v.subscription_id=s.subscription_id) <= 100
ORDER BY s.subscription_id LIMIT $7";
