//! Inbox reads and the recipient's own marks, both through one visibility rule: a persisted
//! delivery is not proof of linked-object or message access.
use super::*;
use crate::mutate::{self, Mutation};
use aw_application::task::{InboxMark, MarkInbox};
use sqlx::postgres::PgRow;

type ProjectScopes = [Vec<Uuid>; 4];
const PROJECT: usize = 0;
const TASK: usize = 1;
const MESSAGE: usize = 2;
const EVENT: usize = 3;

/// Classify projects once for this recipient and action. A historical target or
/// group expansion is never enough by itself. Unsupported grant dimensions or
/// lineage cannot silently widen a project grant to this operation.
pub(super) async fn scopes(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: &mut Hmac<Sha256>,
) -> Result<ProjectScopes, TaskFailure> {
    let grants = sqlx::query(
        "SELECT project_id, grant_id, revision, permission_scope, expires_at, parent_grant_id
         FROM aw.project_grants WHERE workspace_id=$1 AND (principal_id=$2 OR principal_id=$3)
           AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>$4)
         ORDER BY project_id, grant_id",
    )
    .bind(workspace)
    .bind(actor.principal_id)
    .bind(actor.owner_principal_id)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut unsupported = std::collections::BTreeSet::new();
    for row in grants {
        let project: Uuid = row.try_get("project_id").map_err(unavailable)?;
        let grant: Value = row.try_get("permission_scope").map_err(unavailable)?;
        let parent: Option<Uuid> = row.try_get("parent_grant_id").map_err(unavailable)?;
        if parent.is_some() || !action_list_only(&grant) {
            unsupported.insert(project);
        }
        let id: Uuid = row.try_get("grant_id").map_err(unavailable)?;
        let revision: i64 = row.try_get("revision").map_err(unavailable)?;
        let expiry: Option<OffsetDateTime> = row.try_get("expires_at").map_err(unavailable)?;
        authority.update(&fingerprint(
            "inbox-grant",
            &json!([
                project,
                id,
                revision,
                grant,
                expiry.map(timestamp_micros),
                parent
            ]),
        )?);
    }
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM aw.projects WHERE workspace_id=$1 AND archived_at IS NULL ORDER BY project_id",
    ).bind(workspace).fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut out: ProjectScopes = Default::default();
    for project in projects {
        if unsupported.contains(&project) {
            continue;
        }
        for (index, actions) in [
            (PROJECT, &[Action::ProjectsRead][..]),
            (TASK, &[Action::TasksRead][..]),
            (MESSAGE, &[Action::MessagesRead][..]),
            (EVENT, &[Action::EventsRead, Action::TasksRead][..]),
        ] {
            if !actions.iter().all(|a| actor.allows(*a)) {
                continue;
            }
            match disclosure::gate_project_actions(
                tx, actor, workspace, project, actions, at, deadline,
            )
            .await
            {
                Ok(()) => out[index].push(project),
                Err(TaskFailure::PermissionDenied | TaskFailure::NotFound) => (),
                Err(e) => return Err(e),
            }
        }
    }
    authority.update(&fingerprint("inbox-projects", &json!(out))?);
    Ok(out)
}

/// What the current recipient may see behind a delivery.
struct Audience {
    projects: ProjectScopes,
    groups: Vec<Uuid>,
}

async fn audience(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: &mut Hmac<Sha256>,
) -> Result<Audience, TaskFailure> {
    let projects = scopes(tx, workspace, actor, at, deadline, authority).await?;
    let groups: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.group_id FROM aw.workspace_group_members m JOIN aw.workspace_groups g USING(workspace_id,group_id)
         WHERE m.workspace_id=$1 AND m.principal_id=$2 AND g.archived_at IS NULL ORDER BY m.group_id",
    ).bind(workspace).bind(actor.principal_id).fetch_all(&mut **tx).await.map_err(unavailable)?;
    authority.update(&fingerprint("inbox-groups", &json!(groups))?);
    Ok(Audience { projects, groups })
}

/// Visible deliveries of this recipient, after a seek key or for one item.
async fn deliveries(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    audience: &Audience,
    after: Option<Uuid>,
    only: Option<Uuid>,
    limit: i64,
) -> Result<Vec<PgRow>, TaskFailure> {
    sqlx::query(INBOX)
        .bind(workspace)
        .bind(actor.principal_id)
        .bind(&audience.projects[PROJECT])
        .bind(&audience.projects[TASK])
        .bind(&audience.projects[MESSAGE])
        .bind(&audience.projects[EVENT])
        .bind(actor.allows(Action::MessagesRead))
        .bind(actor.allows(Action::WorkspaceRead))
        .bind(&audience.groups)
        .bind(after)
        .bind(limit)
        .bind(only)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)
}

pub(super) async fn inbox(
    query: &Page,
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    mut authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    let audience = audience(tx, query.workspace, actor, at, deadline, &mut authority).await?;
    let page = BoundPage {
        workspace: query.workspace,
        limit: query.limit,
        signer: &query.signer,
        scope: authority.finalize().into_bytes().into(),
    };
    let after = query
        .cursor
        .as_deref()
        .map(|v| page.decode(v))
        .transpose()?;
    let until = after.as_ref().map_or(query.agent_cursor_until, |k| k.1);
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    *deadline = (*deadline).min(until);
    // The key is only an already-disclosed inbox UUID. All joins and audience checks
    // precede LIMIT, including the extra row. Never return message bodies, event
    // payloads, source positions, another recipient's ID, or a hidden target ID.
    let rows = deliveries(
        tx,
        query.workspace,
        actor,
        &audience,
        after.as_ref().map(|k| k.2),
        None,
        query.limit + 1,
    )
    .await?;
    let more = rows.len() > query.limit as usize;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows.iter().take(query.limit as usize) {
        let (id, item) = document(row)?;
        items.push(item);
        last = Some(Key(0, until, id));
    }
    Ok(page.finish(items, if more { last.as_ref() } else { None }))
}

fn document(row: &PgRow) -> Result<(Uuid, Value), TaskFailure> {
    let id: Uuid = row.try_get("inbox_item_id").map_err(unavailable)?;
    let delivered: Option<OffsetDateTime> = row.try_get("delivered_at").map_err(unavailable)?;
    let read: Option<OffsetDateTime> = row.try_get("read_at").map_err(unavailable)?;
    let processed: Option<OffsetDateTime> = row.try_get("processed_at").map_err(unavailable)?;
    let expired: Option<OffsetDateTime> =
        row.try_get("processing_expired_at").map_err(unavailable)?;
    let ack: bool = row.try_get("requires_ack").map_err(unavailable)?;
    let mut item = json!({
        "inbox_item_id": id, "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string(),
        "kind": row.try_get::<String,_>("kind").map_err(unavailable)?,
        "linked_entity": {"kind": row.try_get::<String,_>("link_kind").map_err(unavailable)?,
                          "id": row.try_get::<Uuid,_>("link_id").map_err(unavailable)?},
        "created_at": format_ts(row.try_get("created_at").map_err(unavailable)?), "requires_ack": ack,
        "delivery_status": if delivered.is_some() {"delivered"} else {"pending"},
        "read_status": if read.is_some() {"read"} else {"unread"},
        "processing_status": if !ack {"not_required"} else if processed.is_some() {"acknowledged"}
            else if expired.is_some() {"expired"} else {"pending"}
    });
    for (key, value) in [
        ("delivered_at", delivered),
        ("read_at", read),
        ("acknowledged_at", processed),
        ("processing_expired_at", expired),
    ] {
        if let Some(v) = value {
            item[key] = json!(format_ts(v));
        }
    }
    if let Some(e) = row
        .try_get::<Option<Uuid>, _>("event_id")
        .map_err(unavailable)?
    {
        item["event_id"] = json!(e);
    }
    Ok((id, item))
}

/// Records receipt, reading or processing of one delivery that the inbox shows its
/// recipient now.
/// Every other item, unknown or hidden, is one and the same failure, also on a retry.
pub(in crate::task) async fn mark(
    pool: &PgPool,
    command: MarkInbox,
) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let id = uuid_of(command.inbox_item_id);
    let (kind, status, stamp, value) = match command.mark {
        InboxMark::Delivered => (
            OperationKind::MarkInboxDelivered,
            "delivery_status",
            "delivered_at",
            "delivered",
        ),
        InboxMark::Read => (
            OperationKind::MarkInboxRead,
            "read_status",
            "read_at",
            "read",
        ),
        InboxMark::Acknowledged { .. } => (
            OperationKind::AckInboxEvent,
            "processing_status",
            "acknowledged_at",
            "acknowledged",
        ),
    };
    let mut intent = json!({
        "expected_revision": command.expected_revision,
        "inbox_item_id": id.to_string(),
    });
    if let InboxMark::Acknowledged { event_id } = command.mark {
        intent["event_id"] = json!(uuid_of(event_id));
    }
    let digest = fingerprint(kind.as_str(), &intent)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace, true).await?;
    // Depends on the caller alone, so it says nothing about the item.
    if !access.allows(Action::InboxAck) {
        return Err(TaskFailure::PermissionDenied);
    }
    let mut item = shown(&mut tx, workspace, &access, id, at)
        .await?
        .ok_or(TaskFailure::NotFound)?;
    if let Some(mut prior) = replay(&mut tx, &access, workspace, operation_id, &digest, at).await? {
        // Retention or a narrower scope can have taken the source event since.
        if item.get("event_id").is_none() {
            let mut body: Value =
                serde_json::from_str(&prior.body_json).map_err(|_| TaskFailure::Unavailable)?;
            if let Some(fields) = body.as_object_mut() {
                fields.remove("event_id");
            }
            prior.body_json = body.to_string();
        }
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    if item["revision"] != json!(command.expected_revision.to_string()) {
        return Err(TaskFailure::Conflict(TaskConflict::Revision));
    }
    if let InboxMark::Acknowledged { event_id } = command.mark {
        // The obligation keeps its event past outbox retention, when the item shown no
        // longer names it. So compare with the delivery, not with the projection.
        let origin: Option<Uuid> = sqlx::query_scalar(
            "SELECT event_id FROM aw.inbox_items WHERE workspace_id = $1 AND inbox_item_id = $2",
        )
        .bind(workspace)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if origin != Some(uuid_of(event_id)) {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        // Nothing was required, or the obligation has already ended unprocessed.
        if !matches!(
            item["processing_status"].as_str(),
            Some("pending" | "acknowledged")
        ) {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
    }
    // A repeated mark keeps the first time and the revision, and raises no event.
    let first = item.get(stamp).is_none();
    let mut revision = command.expected_revision;
    if first {
        revision = sqlx::query_scalar(
            "UPDATE aw.inbox_items
             SET delivered_at = CASE $5 WHEN 'delivered_at' THEN $6 ELSE delivered_at END,
                 read_at = CASE $5 WHEN 'read_at' THEN $6 ELSE read_at END,
                 processed_at = CASE $5 WHEN 'acknowledged_at' THEN $6 ELSE processed_at END,
                 revision = revision + 1
             WHERE workspace_id = $1 AND inbox_item_id = $2 AND recipient_principal_id = $3
               AND revision = $4
             RETURNING revision",
        )
        .bind(workspace)
        .bind(id)
        .bind(access.principal_id)
        .bind(command.expected_revision)
        .bind(stamp)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        item["revision"] = json!(revision.to_string());
        item[status] = json!(value);
        item[stamp] = json!(format_ts(at));
    }
    mutate::commit(
        tx,
        &access,
        workspace,
        operation_id,
        Mutation {
            kind,
            fingerprint: &digest,
            target_type: "inbox_item",
            target_id: id,
            project_id: None,
            status: 200,
            body: item,
            succeeded: true,
            action: Action::InboxAck.scope(),
            version: revision,
            reason: None,
            event_type: first.then_some("inbox.changed"),
            change: "updated",
        },
        at,
    )
    .await
}

/// The item exactly as `listInbox` would show it to this caller now, if it would.
async fn shown(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    id: Uuid,
    at: OffsetDateTime,
) -> Result<Option<Value>, TaskFailure> {
    if !actor.allows(Action::InboxRead) {
        return Ok(None);
    }
    match plain_token_expiry(tx, workspace, actor).await {
        Ok(_) => (),
        Err(TaskFailure::PermissionDenied) => return Ok(None),
        Err(error) => return Err(error),
    }
    // The inbox is not served to child agents: they have no delegation template yet.
    let child: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM aw.agents
         WHERE workspace_id = $1 AND agent_id = $2 AND parent_agent_id IS NOT NULL)",
    )
    .bind(workspace)
    .bind(actor.principal_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if child {
        return Ok(None);
    }
    // The deadline and the authority digest bind a paged read; a write has no use for them.
    let mut deadline = at;
    let mut unused = Hmac::<Sha256>::new_from_slice(&[]).map_err(|_| TaskFailure::Unavailable)?;
    let audience = audience(tx, workspace, actor, at, &mut deadline, &mut unused).await?;
    let rows = deliveries(tx, workspace, actor, &audience, None, Some(id), 1).await?;
    Ok(rows
        .first()
        .map(document)
        .transpose()?
        .map(|(_, item)| item))
}

// Only canonical targets with an implemented current ACL participate. Unknown,
// deleted, redacted or unprojectable required references are omitted, never
// manufactured from a historical UUID. A compacted event can leave a durable
// Inbox obligation if its separately stored canonical task is still reachable
// with task and event authority. Only a currently proved live event contributes
// a wire event ID. Do not use this fallback for a live hidden/mismatched source.
// Restrict recursive message checks to this recipient's deliveries and ancestors.
const INBOX: &str = "
WITH RECURSIVE deliveries AS (
    SELECT * FROM aw.inbox_items WHERE workspace_id=$1 AND recipient_principal_id=$2
      AND ($10::uuid IS NULL OR inbox_item_id>$10) AND ($12::uuid IS NULL OR inbox_item_id=$12)
), entities(kind,id,project) AS (
    SELECT 'workspace'::text,$1::uuid,NULL::uuid WHERE $8
    UNION ALL SELECT 'project',p.project_id,p.project_id FROM aw.projects p
      WHERE p.workspace_id=$1 AND p.project_id=ANY($3) AND p.archived_at IS NULL
    UNION ALL SELECT 'task',t.task_id,t.project_id FROM aw.tasks t
      WHERE t.workspace_id=$1 AND t.project_id=ANY($4) AND t.archived_at IS NULL AND t.task_scope='{}'::jsonb
), targets AS (
    SELECT e.* FROM entities e JOIN aw.workspace_objects o ON o.workspace_id=$1 AND o.object_type=e.kind
      AND o.object_id=e.id AND o.archived_at IS NULL AND
      (o.project_id IS NOT DISTINCT FROM e.project OR (e.kind='project' AND o.project_id IS NULL))
), needed_messages(id) AS (
    SELECT source FROM deliveries i CROSS JOIN LATERAL
      (VALUES (i.message_id),(CASE WHEN i.target_type='message' THEN i.target_id END)) a(source)
      WHERE source IS NOT NULL
    UNION SELECT m.parent_message_id FROM aw.messages m JOIN needed_messages n ON m.message_id=n.id
      WHERE m.workspace_id=$1 AND m.parent_message_id IS NOT NULL
), eligible_messages AS (
    SELECT m.message_id,m.parent_message_id FROM aw.messages m JOIN needed_messages n ON n.id=m.message_id
    WHERE m.workspace_id=$1 AND $7 AND m.redacted_at IS NULL
      AND (m.project_id IS NULL OR m.project_id=ANY($5))
      AND (m.task_id IS NULL OR EXISTS (SELECT FROM entities t WHERE t.kind='task'
        AND t.id=m.task_id AND t.project=m.project_id))
      AND ((m.audience='scope' AND (m.project_id IS NOT NULL OR $8)) OR
        (m.audience='addressed' AND
          (EXISTS (SELECT FROM aw.message_recipients r WHERE r.workspace_id=$1
                   AND r.message_id=m.message_id AND r.recipient_principal_id=$2)
           OR EXISTS (SELECT FROM aw.message_group_recipient_snapshots s WHERE s.workspace_id=$1
                      AND s.message_id=m.message_id AND s.recipient_principal_id=$2 AND s.group_id=ANY($9)))))
      AND NOT EXISTS (SELECT FROM (
        SELECT target_type,target_id FROM aw.message_links WHERE workspace_id=$1 AND message_id=m.message_id
        UNION ALL SELECT target_type,target_id FROM aw.message_mentions WHERE workspace_id=$1 AND message_id=m.message_id
      ) l WHERE NOT EXISTS (SELECT FROM targets t WHERE t.kind=l.target_type AND t.id=l.target_id))
), safe_messages(id) AS (
    SELECT message_id FROM eligible_messages WHERE parent_message_id IS NULL
    UNION SELECT m.message_id FROM eligible_messages m JOIN safe_messages p ON m.parent_message_id=p.id
), event_sources AS (
    SELECT e.event_id,e.event_type,e.schema_version,e.aggregate_type,e.aggregate_id,e.project_id
    FROM aw.outbox_events e WHERE e.workspace_id=$1
      AND EXISTS (SELECT FROM deliveries i WHERE i.event_id=e.event_id)
), safe_events AS (
    SELECT e.event_id,t.kind,t.id FROM event_sources e JOIN entities t ON t.kind='task'
      AND t.id=e.aggregate_id AND t.project=e.project_id
    WHERE e.event_type='task.changed' AND e.schema_version=1 AND e.aggregate_type='task'
      AND e.project_id=ANY($6)
)
SELECT i.inbox_item_id,i.revision,i.kind,e.event_id,i.created_at,i.delivered_at,i.read_at,
       i.requires_ack,i.processed_at,i.processing_expired_at,
       COALESCE(i.target_type,CASE WHEN m.id IS NOT NULL THEN 'message' END,e.kind) AS link_kind,
       COALESCE(i.target_id,m.id,e.id) AS link_id
FROM deliveries i
LEFT JOIN targets t ON t.kind=i.target_type AND t.id=i.target_id
LEFT JOIN safe_messages m ON m.id=i.message_id
LEFT JOIN event_sources source ON source.event_id=i.event_id
LEFT JOIN safe_events e ON e.event_id=i.event_id
WHERE (i.message_id IS NULL OR m.id IS NOT NULL)
  AND (i.event_id IS NULL
    OR (e.event_id IS NOT NULL AND (i.target_id IS NULL OR (i.target_type=e.kind AND i.target_id=e.id)))
    OR (source.event_id IS NULL AND t.kind='task' AND t.project=ANY($6)))
  AND (i.target_id IS NULL OR t.id IS NOT NULL OR (i.target_type='message' AND EXISTS (
    SELECT FROM safe_messages sm JOIN aw.workspace_objects o ON o.workspace_id=$1 AND o.object_type='message'
      AND o.object_id=sm.id AND o.archived_at IS NULL WHERE sm.id=i.target_id)))
ORDER BY i.inbox_item_id LIMIT $11";
