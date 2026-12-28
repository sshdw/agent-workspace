//! Shared idempotent mutation receipt for knowledge and artifacts.

use aw_application::{
    operation::OperationKind,
    task::{TaskFailure, TaskOutcome},
};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::outbox::{self, Audit, Fact, Receipt};
use crate::task::{self, Access};

pub(crate) struct Mutation<'a> {
    pub kind: OperationKind,
    pub fingerprint: &'a [u8],
    pub target_type: &'a str,
    pub target_id: Uuid,
    pub project_id: Option<Uuid>,
    pub status: u16,
    pub body: Value,
    pub succeeded: bool,
    pub action: &'a str,
    pub version: i64,
    pub reason: Option<&'a str>,
    pub event_type: Option<&'a str>,
    pub change: &'a str,
}

pub(crate) async fn replay_authorized(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    fingerprint: &[u8],
    at: OffsetDateTime,
    action: aw_domain::identity::Action,
) -> Result<Option<TaskOutcome>, TaskFailure> {
    let Some(prior) = task::replay(tx, access, workspace_id, operation_id, fingerprint, at).await?
    else {
        return Ok(None);
    };
    if prior.status < 400
        && let Ok(value) = serde_json::from_str::<Value>(&prior.body_json)
    {
        let id = value
            .get("knowledge_id")
            .or_else(|| value.get("artifact_id"))
            .or_else(|| value.get("upload_id"))
            .or_else(|| value.get("folder_id"))
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok());
        if let Some(id) = id {
            let project: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT project_id FROM aw.knowledge_items
                 WHERE workspace_id = $1 AND knowledge_id = $2
                 UNION ALL
                 SELECT project_id FROM aw.artifacts
                 WHERE workspace_id = $1 AND artifact_id = $2
                 UNION ALL
                 SELECT a.project_id FROM aw.artifact_uploads u
                 JOIN aw.artifacts a ON a.workspace_id = u.workspace_id AND a.artifact_id = u.artifact_id
                 WHERE u.workspace_id = $1 AND u.upload_id = $2
                 UNION ALL
                 SELECT project_id FROM aw.folders
                 WHERE workspace_id = $1 AND folder_id = $2",
            )
            .bind(workspace_id)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(task::unavailable)?;
            let Some(project_id) = project else {
                return Err(TaskFailure::NotFound);
            };
            task::apply_gate(
                task::disclosure::gate_scope(tx, access, workspace_id, project_id, action, at)
                    .await?,
            )?;
        }
    }
    Ok(Some(prior))
}

pub(crate) async fn commit(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    effect: Mutation<'_>,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id,
            actor_id: access.principal_id,
            operation_id,
            kind: effect.kind,
            fingerprint: effect.fingerprint,
            target_type: effect.target_type,
            target_id: effect.target_id,
            status: i32::from(effect.status),
            body: &effect.body,
            succeeded: effect.succeeded,
            at,
        },
    )
    .await
    .map_err(task::unavailable)?;
    outbox::insert_audit(
        &mut tx,
        Audit {
            workspace_id,
            project_id: effect.project_id,
            actor_id: access.principal_id,
            session_id: None,
            operation_id: Some(operation_id),
            target_type: effect.target_type,
            target_id: effect.target_id,
            target_version: effect.version,
            action: effect.action,
            result: if effect.succeeded {
                "succeeded"
            } else {
                "denied"
            },
            reason: effect.reason,
            at,
            request_id: access.request_id,
        },
    )
    .await
    .map_err(task::unavailable)?;
    if effect.succeeded
        && let Some(event_type) = effect.event_type
    {
        let facts = [Fact {
            event_type,
            aggregate_type: effect.target_type,
            aggregate_id: effect.target_id,
            aggregate_version: effect.version.max(1),
            change: effect.change,
        }];
        outbox::insert_facts(
            &mut tx,
            outbox::OutboxWrite {
                workspace_id,
                project_id: effect.project_id,
                actor_id: access.principal_id,
                session_id: None,
                operation_id,
                at,
                facts: &facts,
            },
        )
        .await
        .map_err(task::unavailable)?;
    }
    let body_json = serde_json::to_string(&effect.body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(task::unavailable)?;
    Ok(TaskOutcome {
        status: effect.status,
        body_json,
        replay: false,
    })
}
