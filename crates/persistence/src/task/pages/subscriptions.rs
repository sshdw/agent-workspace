//! The caller's own subscriptions: the list, and the writes that go by its rule.
//!
//! An entry is disclosed whole or not at all. Only workspace, project and task
//! targets have a settled read rule here: any other kind, a `path_filter` (the
//! wire shape cannot carry it) or a `project_id` that disagrees with the target
//! omits the entry before the page limit.
use super::*;
use crate::mutate::{self, Mutation};
use aw_application::task::{EventScope, Subscribe, SubscriptionTarget, Unsubscribe};
use std::collections::BTreeSet;

/// The contract's bound on the targets and on the event types of one subscription.
const MAX_SELECTORS: usize = 100;

type Row = (Uuid, i64, String, Value, Vec<String>);

pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    mut authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    let scopes =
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
    let rows = readable(
        tx,
        bound.workspace,
        access,
        &scopes,
        after.map(|key| key.2),
        bound.limit + 1,
        None,
    )
    .await?;
    let more = rows.len() > bound.limit as usize;
    let mut last = None;
    let items = rows
        .into_iter()
        .take(bound.limit as usize)
        .map(|row| {
            last = Some(Key(0, until, row.0));
            document(row)
        })
        .collect();
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}

fn document((id, revision, event_scope, targets, event_types): Row) -> Value {
    json!({"subscription_id": id, "revision": revision.to_string(),
        "targets": targets, "event_types": event_types, "event_scope": event_scope})
}

/// Current subscriptions whose every target the caller can read, or the one named by
/// `only` under the same rule, also after it ended.
async fn readable(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    [projects, task_projects, ..]: &communication::ProjectScopes,
    after: Option<Uuid>,
    limit: i64,
    only: Option<Uuid>,
) -> Result<Vec<Row>, TaskFailure> {
    sqlx::query_as(SUBSCRIPTIONS)
        .bind(workspace)
        .bind(access.principal_id)
        .bind(access.allows(Action::WorkspaceRead))
        .bind(projects)
        .bind(task_projects)
        .bind(after)
        .bind(limit)
        .bind(only)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)
}

async fn own(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    id: Uuid,
    at: OffsetDateTime,
) -> Result<Option<Row>, TaskFailure> {
    // The deadline and the authority digest bind a paged read; a write has no use for them.
    let mut deadline = at;
    let mut unused = Hmac::<Sha256>::new_from_slice(&[]).map_err(|_| TaskFailure::Unavailable)?;
    let scopes =
        communication::scopes(tx, workspace, access, at, &mut deadline, &mut unused).await?;
    Ok(readable(tx, workspace, access, &scopes, None, 1, Some(id))
        .await?
        .pop())
}

/// Both selections are sets, and `selected` has to select something.
fn checked_selection(command: &Subscribe) -> Result<(), TaskFailure> {
    let (targets, types) = (&command.targets, &command.event_types);
    let distinct_targets: BTreeSet<_> = targets.iter().map(|t| (&t.kind, t.id)).collect();
    let distinct_types: BTreeSet<_> = types.iter().collect();
    let named = |text: &String| {
        text.len() <= 100
            && text.starts_with(|c: char| c.is_ascii_lowercase())
            && text
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
    };
    if targets.len() > MAX_SELECTORS
        || types.len() > MAX_SELECTORS
        || distinct_targets.len() != targets.len()
        || distinct_types.len() != types.len()
        || !types.iter().all(named)
        || targets.iter().any(|t| t.revision.is_some_and(|r| r < 1))
        || (command.event_scope == EventScope::Selected && targets.is_empty() && types.is_empty())
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

/// Creates a subscription that `listSubscriptions` shows its owner now. A target that
/// would keep it out of the list is one and the same failure, whatever the cause.
pub(in crate::task) async fn subscribe(
    pool: &PgPool,
    mut command: Subscribe,
) -> Result<TaskOutcome, TaskFailure> {
    checked_selection(&command)?;
    // Sets: a retry that lists the same selection in another order is the same request.
    command
        .targets
        .sort_by(|a, b| (&a.kind, a.id).cmp(&(&b.kind, b.id)));
    command.event_types.sort_unstable();
    let workspace = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let digest = fingerprint(
        OperationKind::Subscribe.as_str(),
        &json!({
            "event_scope": command.event_scope.as_str(),
            "event_types": command.event_types,
            "targets": command.targets.iter().map(|t| json!([
                t.kind, uuid_of(t.id), t.project_id.map(uuid_of), t.revision
            ])).collect::<Vec<_>>(),
        }),
    )?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace, true).await?;
    // Depends on the caller alone, so it says nothing about a target.
    if !access.allows(Action::SubscriptionsManage)
        || !serves(&mut tx, workspace, &access, Action::EventsRead).await?
    {
        return Err(TaskFailure::PermissionDenied);
    }
    let hidden = TaskFailure::Unprocessable("invalid_reference");
    if let Some(prior) = replay(&mut tx, &access, workspace, operation_id, &digest, at).await? {
        let body: Value =
            serde_json::from_str(&prior.body_json).map_err(|_| TaskFailure::Unavailable)?;
        let id = body["subscription_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(TaskFailure::Unavailable)?;
        own(&mut tx, workspace, &access, id, at)
            .await?
            .ok_or(hidden)?;
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.subscriptions (workspace_id, subscription_id, subscriber_principal_id,
             event_scope, created_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(workspace)
    .bind(id)
    .bind(access.principal_id)
    .bind(command.event_scope.as_str())
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO aw.subscription_event_types (workspace_id, subscription_id, event_type)
         SELECT $1, $2, unnest($3::text[])",
    )
    .bind(workspace)
    .bind(id)
    .bind(&command.event_types)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    if !insert_targets(&mut tx, workspace, id, &command.targets).await? {
        return Err(hidden);
    }
    // The list's own query judges the new row. A refusal rolls everything back.
    let row = own(&mut tx, workspace, &access, id, at)
        .await?
        .ok_or(hidden)?;
    let revision = row.1;
    mutate::commit(
        tx,
        &access,
        workspace,
        operation_id,
        Mutation {
            kind: OperationKind::Subscribe,
            fingerprint: &digest,
            target_type: "subscription",
            target_id: id,
            project_id: None,
            status: 201,
            body: document(row),
            succeeded: true,
            action: Action::SubscriptionsManage.scope(),
            version: revision,
            reason: None,
            event_type: Some("subscription.changed"),
            change: "created",
        },
        at,
    )
    .await
}

/// Stores the targets that can be referenced at all; false if one of them cannot.
/// Readability is not judged here.
async fn insert_targets(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    id: Uuid,
    targets: &[SubscriptionTarget],
) -> Result<bool, TaskFailure> {
    if targets
        .iter()
        .any(|t| !matches!(t.kind.as_str(), "workspace" | "project" | "task"))
    {
        return Ok(false);
    }
    // Projects and tasks are registered with their creation, a workspace is not.
    if targets.iter().any(|t| t.kind == "workspace") {
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, archived_at)
             SELECT workspace_id, workspace_id, 'workspace', archived_at
             FROM aw.workspaces WHERE workspace_id = $1
             ON CONFLICT DO NOTHING",
        )
        .bind(workspace)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    let kinds: Vec<&str> = targets.iter().map(|t| t.kind.as_str()).collect();
    let ids: Vec<Uuid> = targets.iter().map(|t| uuid_of(t.id)).collect();
    let projects: Vec<Option<Uuid>> = targets.iter().map(|t| t.project_id.map(uuid_of)).collect();
    let revisions: Vec<Option<i64>> = targets.iter().map(|t| t.revision).collect();
    // A stated revision has to be one that the target has reached.
    let stored = sqlx::query(
        "INSERT INTO aw.subscription_targets (workspace_id, subscription_id, target_type,
             target_id, project_id, target_revision)
         SELECT $1, $2, n.kind, n.id, n.project_id, n.revision
         FROM unnest($3::text[], $4::uuid[], $5::uuid[], $6::bigint[])
             AS n(kind, id, project_id, revision)
         JOIN aw.workspace_objects o
           ON o.workspace_id = $1 AND o.object_type = n.kind AND o.object_id = n.id
         WHERE (n.project_id IS NULL OR EXISTS (SELECT FROM aw.projects p
                 WHERE p.workspace_id = $1 AND p.project_id = n.project_id))
           AND (n.revision IS NULL OR n.revision <= CASE n.kind
                 WHEN 'task' THEN (SELECT t.revision FROM aw.tasks t
                      WHERE t.workspace_id = $1 AND t.task_id = n.id)
                 WHEN 'project' THEN (SELECT p.revision FROM aw.projects p
                      WHERE p.workspace_id = $1 AND p.project_id = n.id)
                 ELSE (SELECT w.revision FROM aw.workspaces w WHERE w.workspace_id = $1) END)",
    )
    .bind(workspace)
    .bind(id)
    .bind(&kinds)
    .bind(&ids)
    .bind(&projects)
    .bind(&revisions)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(stored.rows_affected() == targets.len() as u64)
}

/// Ends the caller's own subscription, also one that `listSubscriptions` omits since a
/// target became unreadable: leaving needs no access to it, and the answer tells
/// nothing about it. An unknown, foreign or ended one is one and the same failure.
///
/// The authorization epoch stays: no snapshot or replay handle is bound to a
/// subscription yet. One that will be has to bind the revision, which advances here.
pub(in crate::task) async fn unsubscribe(
    pool: &PgPool,
    command: Unsubscribe,
) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let id = uuid_of(command.subscription_id);
    let digest = fingerprint(
        OperationKind::Unsubscribe.as_str(),
        &json!({
            "expected_revision": command.expected_revision,
            "reason": command.reason,
            "subscription_id": id,
        }),
    )?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace, true).await?;
    if !access.allows(Action::SubscriptionsManage) {
        return Err(TaskFailure::PermissionDenied);
    }
    plain_token_expiry(&mut tx, workspace, &access).await?;
    let (revision, ended): (i64, bool) = sqlx::query_as(
        "SELECT revision::bigint, ended_at IS NOT NULL FROM aw.subscriptions
         WHERE workspace_id = $1 AND subscription_id = $2 AND subscriber_principal_id = $3
         FOR UPDATE",
    )
    .bind(workspace)
    .bind(id)
    .bind(access.principal_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    if let Some(prior) = replay(&mut tx, &access, workspace, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    if ended {
        return Err(TaskFailure::NotFound);
    }
    if revision != command.expected_revision {
        return Err(TaskFailure::Conflict(TaskConflict::Revision));
    }
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.subscriptions SET ended_at = $4, revision = revision + 1
         WHERE workspace_id = $1 AND subscription_id = $2 AND subscriber_principal_id = $3
           AND ended_at IS NULL
         RETURNING revision::bigint",
    )
    .bind(workspace)
    .bind(id)
    .bind(access.principal_id)
    .bind(at)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    mutate::commit(
        tx,
        &access,
        workspace,
        operation_id,
        Mutation {
            kind: OperationKind::Unsubscribe,
            fingerprint: &digest,
            target_type: "subscription",
            target_id: id,
            project_id: None,
            status: 204,
            body: json!({}),
            succeeded: true,
            action: Action::SubscriptionsManage.scope(),
            version: revision,
            reason: Some(&command.reason),
            event_type: Some("subscription.changed"),
            change: "removed",
        },
        at,
    )
    .await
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
WHERE s.workspace_id=$1 AND s.subscriber_principal_id=$2
  AND CASE WHEN $8::uuid IS NULL THEN s.ended_at IS NULL ELSE s.subscription_id=$8 END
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
