//! Persist one authorized message, its routing, and recipient inbox rows.
//!
//! Mentions and related links are limited to workspace, project and task targets:
//! those are the only kinds `listMessages` and `getMessage` currently disclose.
//! Any other kind would hide the stored message from its author.
use super::*;
use crate::outbox::{self, Audit, Fact, Receipt};
use aw_application::task::{MessageReference, SendMessage};
use std::collections::BTreeSet;
use time::Duration;

const BODY_MAX: usize = 16000;
const LINK_MAX: usize = 100;

pub(in crate::task) async fn send(
    pool: &PgPool,
    mut command: SendMessage,
) -> Result<TaskOutcome, TaskFailure> {
    checked(&command)?;
    command.scope.recipient_ids.sort_unstable();
    command.scope.group_ids.sort_unstable();
    let workspace = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let digest = fingerprint(OperationKind::SendMessage.as_str(), &canonical(&command))?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace, true).await?;
    if !access.allows(Action::MessagesWrite)
        || !serves(&mut tx, workspace, &access, Action::MessagesRead).await?
    {
        return Err(TaskFailure::PermissionDenied);
    }
    if let Some(prior) = replay(&mut tx, &access, workspace, operation_id, &digest, at).await? {
        let body: Value =
            serde_json::from_str(&prior.body_json).map_err(|_| TaskFailure::Unavailable)?;
        let id = body["message_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(TaskFailure::Unavailable)?;
        let mut deadline = at + Duration::minutes(15);
        if messages::visible_document(&mut tx, workspace, &access, at, &mut deadline, id)
            .await?
            .is_none()
        {
            return Err(TaskFailure::NotFound);
        }
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let hidden = TaskFailure::Unprocessable("invalid_reference");
    let project_id = authorize_scope(&mut tx, workspace, &access, &command, at).await?;
    if let Some(parent) = command.reply_to_id {
        let mut deadline = at + Duration::minutes(15);
        if messages::visible_document(
            &mut tx,
            workspace,
            &access,
            at,
            &mut deadline,
            uuid_of(parent),
        )
        .await?
        .is_none()
        {
            return Err(hidden);
        }
    }
    resolve_links(&mut tx, workspace, &access, &command.mentions, at).await?;
    resolve_links(&mut tx, workspace, &access, &command.related, at).await?;
    let addressed = command.scope.kind == "direct";
    if addressed {
        ensure_recipients(&mut tx, workspace, &command.scope.recipient_ids).await?;
        ensure_groups(&mut tx, workspace, &command.scope.group_ids).await?;
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.messages (workspace_id, message_id, project_id, task_id,
             author_principal_id, parent_message_id, audience, kind, body, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(workspace)
    .bind(id)
    .bind(project_id)
    .bind(command.scope.task_id.map(uuid_of))
    .bind(access.principal_id)
    .bind(command.reply_to_id.map(uuid_of))
    .bind(if addressed { "addressed" } else { "scope" })
    .bind(&command.kind)
    .bind(&command.body)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
         VALUES ($1, $2, 'message', $3)",
    )
    .bind(workspace)
    .bind(id)
    .bind(project_id)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    if addressed {
        insert_audience(&mut tx, workspace, id, &command).await?;
    }
    insert_links(
        &mut tx,
        workspace,
        id,
        "aw.message_mentions",
        &command.mentions,
    )
    .await?;
    insert_links(&mut tx, workspace, id, "aw.message_links", &command.related).await?;
    let inbox = if addressed {
        deliver(&mut tx, workspace, id, &access, &command, at).await?
    } else {
        Vec::new()
    };
    let mut deadline = at + Duration::minutes(15);
    let body = messages::visible_document(&mut tx, workspace, &access, at, &mut deadline, id)
        .await?
        .ok_or(hidden)?;
    commit_send(
        tx,
        &access,
        workspace,
        operation_id,
        &digest,
        id,
        project_id,
        body,
        &inbox,
        at,
    )
    .await
}

fn checked(command: &SendMessage) -> Result<(), TaskFailure> {
    if !matches!(command.kind.as_str(), "text" | "request" | "notice")
        || command.body.trim().is_empty()
        || command.body.chars().count() > BODY_MAX
        || command.mentions.len() > LINK_MAX
        || command.related.len() > LINK_MAX
        || command.scope.recipient_ids.len() > LINK_MAX
        || command.scope.group_ids.len() > LINK_MAX
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let scope = &command.scope;
    let unique = |ids: &[[u8; 16]]| ids.iter().copied().collect::<BTreeSet<_>>().len() == ids.len();
    if !unique(&scope.recipient_ids) || !unique(&scope.group_ids) {
        return Err(TaskFailure::InvalidRequest);
    }
    match scope.kind.as_str() {
        "workspace"
            if scope.project_id.is_none()
                && scope.task_id.is_none()
                && scope.recipient_ids.is_empty()
                && scope.group_ids.is_empty() =>
        {
            Ok(())
        }
        "project"
            if scope.project_id.is_some()
                && scope.task_id.is_none()
                && scope.recipient_ids.is_empty()
                && scope.group_ids.is_empty() =>
        {
            Ok(())
        }
        "task"
            if scope.task_id.is_some()
                && scope.recipient_ids.is_empty()
                && scope.group_ids.is_empty() =>
        {
            Ok(())
        }
        "direct"
            if scope.project_id.is_none()
                && scope.task_id.is_none()
                && (!scope.recipient_ids.is_empty() || !scope.group_ids.is_empty()) =>
        {
            Ok(())
        }
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn canonical(command: &SendMessage) -> Value {
    let mut mentions: Vec<Value> = command.mentions.iter().map(reference_json).collect();
    mentions.sort_by_key(std::string::ToString::to_string);
    let mut related: Vec<Value> = command.related.iter().map(reference_json).collect();
    related.sort_by_key(std::string::ToString::to_string);
    json!({
        "body": command.body,
        "kind": command.kind,
        "mentions": mentions,
        "related": related,
        "reply_to_id": command.reply_to_id.map(|id| uuid_of(id).to_string()),
        "scope": {
            "group_ids": command.scope.group_ids.iter().map(|id| uuid_of(*id).to_string()).collect::<Vec<_>>(),
            "kind": command.scope.kind,
            "project_id": command.scope.project_id.map(|id| uuid_of(id).to_string()),
            "recipient_ids": command.scope.recipient_ids.iter().map(|id| uuid_of(*id).to_string()).collect::<Vec<_>>(),
            "task_id": command.scope.task_id.map(|id| uuid_of(id).to_string()),
        },
    })
}

fn reference_json(reference: &MessageReference) -> Value {
    json!({
        "id": uuid_of(reference.id).to_string(),
        "kind": reference.kind,
        "project_id": reference.project_id.map(|id| uuid_of(id).to_string()),
        "revision": reference.revision,
    })
}

async fn authorize_scope(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    command: &SendMessage,
    at: OffsetDateTime,
) -> Result<Option<Uuid>, TaskFailure> {
    match command.scope.kind.as_str() {
        "workspace" | "direct" => {
            apply_gate(
                disclosure::gate_scope(tx, access, workspace, None, Action::MessagesWrite, at)
                    .await?,
            )?;
            if command.scope.kind == "workspace" && !access.allows(Action::WorkspaceRead) {
                return Err(TaskFailure::NotFound);
            }
            Ok(None)
        }
        "project" => {
            let project = uuid_of(
                command
                    .scope
                    .project_id
                    .ok_or(TaskFailure::InvalidRequest)?,
            );
            live_project(tx, workspace, project).await?;
            apply_gate(
                gate_project(tx, access, workspace, project, Action::MessagesWrite, at).await?,
            )?;
            Ok(Some(project))
        }
        "task" => {
            let task = uuid_of(command.scope.task_id.ok_or(TaskFailure::InvalidRequest)?);
            let project: Option<Uuid> = sqlx::query_scalar(
                "SELECT project_id FROM aw.tasks
                 WHERE workspace_id=$1 AND task_id=$2 AND archived_at IS NULL
                   AND task_scope='{}'::jsonb",
            )
            .bind(workspace)
            .bind(task)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            let Some(project) = project else {
                return Err(TaskFailure::NotFound);
            };
            live_project(tx, workspace, project).await?;
            apply_gate(
                gate_project(tx, access, workspace, project, Action::MessagesWrite, at).await?,
            )?;
            apply_gate(gate_project(tx, access, workspace, project, Action::TasksRead, at).await?)?;
            if command
                .scope
                .project_id
                .is_some_and(|named| uuid_of(named) != project)
            {
                return Err(TaskFailure::InvalidRequest);
            }
            Ok(Some(project))
        }
        _ => Err(TaskFailure::InvalidRequest),
    }
}

async fn live_project(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    project: Uuid,
) -> Result<(), TaskFailure> {
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT archived_at IS NULL FROM aw.projects WHERE workspace_id=$1 AND project_id=$2",
    )
    .bind(workspace)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    match live {
        Some(true) => Ok(()),
        _ => Err(TaskFailure::NotFound),
    }
}

async fn resolve_links(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    links: &[MessageReference],
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    let hidden = TaskFailure::Unprocessable("invalid_reference");
    let mut seen = BTreeSet::new();
    for link in links {
        if !matches!(link.kind.as_str(), "workspace" | "project" | "task")
            || !seen.insert((link.kind.clone(), link.id))
            || link.revision.is_some_and(|revision| revision < 1)
        {
            return Err(hidden);
        }
        let id = uuid_of(link.id);
        match link.kind.as_str() {
            "workspace" => {
                if id != workspace || link.project_id.is_some() {
                    return Err(hidden);
                }
                apply_gate(
                    disclosure::gate_scope(tx, access, workspace, None, Action::WorkspaceRead, at)
                        .await?,
                )
                .map_err(|_| hidden)?;
            }
            "project" => {
                live_project(tx, workspace, id).await.map_err(|_| hidden)?;
                if link
                    .project_id
                    .is_some_and(|project| uuid_of(project) != id)
                {
                    return Err(hidden);
                }
                apply_gate(
                    gate_project(tx, access, workspace, id, Action::ProjectsRead, at)
                        .await
                        .map_err(|_| hidden)?,
                )
                .map_err(|_| hidden)?;
            }
            "task" => {
                let project: Option<Uuid> = sqlx::query_scalar(
                    "SELECT project_id FROM aw.tasks
                     WHERE workspace_id=$1 AND task_id=$2 AND archived_at IS NULL
                       AND task_scope='{}'::jsonb",
                )
                .bind(workspace)
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
                let Some(project) = project else {
                    return Err(hidden);
                };
                if link
                    .project_id
                    .is_some_and(|named| uuid_of(named) != project)
                {
                    return Err(hidden);
                }
                apply_gate(
                    gate_project(tx, access, workspace, project, Action::TasksRead, at)
                        .await
                        .map_err(|_| hidden)?,
                )
                .map_err(|_| hidden)?;
            }
            _ => return Err(hidden),
        }
        let registered: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM aw.workspace_objects
             WHERE workspace_id=$1 AND object_type=$2 AND object_id=$3 AND archived_at IS NULL)",
        )
        .bind(workspace)
        .bind(&link.kind)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !registered && link.kind != "workspace" {
            return Err(hidden);
        }
        if link.kind == "workspace" && !registered {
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
        if let Some(revision) = link.revision {
            let current: Option<i64> = match link.kind.as_str() {
                "task" => sqlx::query_scalar(
                    "SELECT revision FROM aw.tasks WHERE workspace_id=$1 AND task_id=$2",
                )
                .bind(workspace)
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?,
                "project" => sqlx::query_scalar(
                    "SELECT revision FROM aw.projects WHERE workspace_id=$1 AND project_id=$2",
                )
                .bind(workspace)
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?,
                _ => sqlx::query_scalar("SELECT revision FROM aw.workspaces WHERE workspace_id=$1")
                    .bind(workspace)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(unavailable)?,
            };
            if current.is_none_or(|current| revision > current) {
                return Err(hidden);
            }
        }
    }
    Ok(())
}

async fn ensure_recipients(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    recipients: &[[u8; 16]],
) -> Result<(), TaskFailure> {
    let hidden = TaskFailure::Unprocessable("invalid_reference");
    for recipient in recipients {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM aw.principals p
                LEFT JOIN aw.memberships m
                  ON m.workspace_id=p.workspace_id AND m.principal_id=p.principal_id
                WHERE p.workspace_id=$1 AND p.principal_id=$2 AND p.disabled_at IS NULL
                  AND (p.kind <> 'human' OR m.removed_at IS NULL)
             )",
        )
        .bind(workspace)
        .bind(uuid_of(*recipient))
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !live {
            return Err(hidden);
        }
    }
    Ok(())
}

async fn ensure_groups(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    groups: &[[u8; 16]],
) -> Result<(), TaskFailure> {
    let hidden = TaskFailure::Unprocessable("invalid_reference");
    for group in groups {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM aw.workspace_groups
             WHERE workspace_id=$1 AND group_id=$2 AND archived_at IS NULL)",
        )
        .bind(workspace)
        .bind(uuid_of(*group))
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !live {
            return Err(hidden);
        }
    }
    Ok(())
}

async fn insert_audience(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    message_id: Uuid,
    command: &SendMessage,
) -> Result<(), TaskFailure> {
    for recipient in &command.scope.recipient_ids {
        sqlx::query(
            "INSERT INTO aw.message_recipients (workspace_id, message_id, recipient_principal_id)
             VALUES ($1, $2, $3)",
        )
        .bind(workspace)
        .bind(message_id)
        .bind(uuid_of(*recipient))
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    for group in &command.scope.group_ids {
        let group = uuid_of(*group);
        sqlx::query(
            "INSERT INTO aw.message_recipient_groups (workspace_id, message_id, group_id)
             VALUES ($1, $2, $3)",
        )
        .bind(workspace)
        .bind(message_id)
        .bind(group)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO aw.message_group_recipient_snapshots
                 (workspace_id, message_id, group_id, recipient_principal_id)
             SELECT $1, $2, $3, m.principal_id
             FROM aw.workspace_group_members m
             JOIN aw.principals p
               ON p.workspace_id=m.workspace_id AND p.principal_id=m.principal_id
             LEFT JOIN aw.memberships mem
               ON mem.workspace_id=p.workspace_id AND mem.principal_id=p.principal_id
             WHERE m.workspace_id=$1 AND m.group_id=$3 AND p.disabled_at IS NULL
               AND (p.kind <> 'human' OR mem.removed_at IS NULL)",
        )
        .bind(workspace)
        .bind(message_id)
        .bind(group)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

async fn insert_links(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    message_id: Uuid,
    table: &str,
    links: &[MessageReference],
) -> Result<(), TaskFailure> {
    for link in links {
        let sql = format!(
            "INSERT INTO {table} (workspace_id, message_id, target_type, target_id)
             VALUES ($1, $2, $3, $4)"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(workspace)
            .bind(message_id)
            .bind(&link.kind)
            .bind(uuid_of(link.id))
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
    }
    Ok(())
}

async fn deliver(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    message_id: Uuid,
    access: &Access,
    command: &SendMessage,
    at: OffsetDateTime,
) -> Result<Vec<Uuid>, TaskFailure> {
    let mut recipients: BTreeSet<Uuid> = command
        .scope
        .recipient_ids
        .iter()
        .map(|id| uuid_of(*id))
        .collect();
    let snapshots: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT recipient_principal_id FROM aw.message_group_recipient_snapshots
         WHERE workspace_id=$1 AND message_id=$2",
    )
    .bind(workspace)
    .bind(message_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    recipients.extend(snapshots);
    recipients.remove(&access.principal_id);
    let kind = match command.kind.as_str() {
        "request" => "request",
        "notice" => "notification",
        _ => "message",
    };
    let mut items = Vec::new();
    for recipient in recipients {
        let inbox_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.inbox_items (workspace_id, inbox_item_id, recipient_principal_id,
                 kind, message_id, dedup_key, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(workspace)
        .bind(inbox_id)
        .bind(recipient)
        .bind(kind)
        .bind(message_id)
        .bind(format!("message:{message_id}"))
        .bind(at)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        items.push(inbox_id);
    }
    Ok(items)
}

#[allow(clippy::too_many_arguments)]
async fn commit_send(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    message_id: Uuid,
    project_id: Option<Uuid>,
    body: Value,
    inbox: &[Uuid],
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id: workspace,
            actor_id: access.principal_id,
            operation_id,
            kind: OperationKind::SendMessage,
            fingerprint: digest,
            target_type: "message",
            target_id: message_id,
            status: 201,
            body: &body,
            succeeded: true,
            at,
        },
    )
    .await
    .map_err(unavailable)?;
    outbox::insert_audit(
        &mut tx,
        Audit {
            workspace_id: workspace,
            project_id,
            actor_id: access.principal_id,
            session_id: None,
            operation_id: Some(operation_id),
            target_type: "message",
            target_id: message_id,
            target_version: 1,
            action: Action::MessagesWrite.scope(),
            result: "succeeded",
            reason: None,
            at,
            request_id: access.request_id,
        },
    )
    .await
    .map_err(unavailable)?;
    let mut facts = vec![Fact {
        event_type: "message.created",
        aggregate_type: "message",
        aggregate_id: message_id,
        aggregate_version: 1,
        change: "created",
    }];
    facts.extend(inbox.iter().map(|id| Fact {
        event_type: "inbox.changed",
        aggregate_type: "inbox_item",
        aggregate_id: *id,
        aggregate_version: 1,
        change: "created",
    }));
    outbox::insert_facts(
        &mut tx,
        outbox::OutboxWrite {
            workspace_id: workspace,
            project_id,
            actor_id: access.principal_id,
            session_id: None,
            operation_id,
            at,
            facts: &facts,
        },
    )
    .await
    .map_err(unavailable)?;
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 201,
        body_json,
        replay: false,
    })
}
