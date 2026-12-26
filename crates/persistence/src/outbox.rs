//! Transactional audit and ordered outbox rows. Callers hold the workspace clock.

use aw_application::operation::OperationKind;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

pub(crate) struct Receipt<'a> {
    pub workspace_id: Uuid,
    pub actor_id: Uuid,
    pub operation_id: Uuid,
    pub kind: OperationKind,
    pub fingerprint: &'a [u8],
    pub target_type: &'a str,
    pub target_id: Uuid,
    pub status: i32,
    pub body: &'a Value,
    pub succeeded: bool,
    pub at: OffsetDateTime,
}

pub(crate) struct Audit<'a> {
    pub workspace_id: Uuid,
    pub project_id: Option<Uuid>,
    pub actor_id: Uuid,
    pub session_id: Option<Uuid>,
    pub operation_id: Option<Uuid>,
    pub target_type: &'a str,
    pub target_id: Uuid,
    pub target_version: i64,
    pub action: &'a str,
    pub result: &'a str,
    pub reason: Option<&'a str>,
    pub at: OffsetDateTime,
}

pub(crate) struct Fact<'a> {
    pub event_type: &'a str,
    pub aggregate_type: &'a str,
    pub aggregate_id: Uuid,
    pub aggregate_version: i64,
    pub change: &'a str,
}

pub(crate) async fn insert_receipt(
    tx: &mut Transaction<'_, Postgres>,
    receipt: Receipt<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO aw.operations (
            workspace_id, actor_principal_id, operation_id, operation_kind, request_fingerprint,
            target_type, target_id, outcome, response_status, response_body, completed_at, result_expires_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(receipt.workspace_id)
    .bind(receipt.actor_id)
    .bind(receipt.operation_id)
    .bind(receipt.kind.as_str())
    .bind(receipt.fingerprint)
    .bind(receipt.target_type)
    .bind(receipt.target_id)
    .bind(if receipt.succeeded {
        "succeeded"
    } else {
        "rejected"
    })
    .bind(receipt.status)
    .bind(receipt.body)
    .bind(receipt.at)
    .bind(receipt.at + Duration::days(7))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_audit(
    tx: &mut Transaction<'_, Postgres>,
    audit: Audit<'_>,
) -> Result<(), sqlx::Error> {
    insert_audit_id(tx, Uuid::new_v4(), audit).await
}

pub(crate) async fn insert_audit_id(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: Uuid,
    audit: Audit<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO aw.audit_records (
            workspace_id, audit_id, project_id, actor_principal_id, session_id, operation_id,
            source_kind, correlation_id, target_type, target_id, target_version, action, result,
            reason, metadata, occurred_at
         ) VALUES ($1, $2, $3, $4, $5, $6, 'hub', $7, $8, $9, $10, $11, $12, $13, '{}'::jsonb, $14)",
    )
    .bind(audit.workspace_id)
    .bind(audit_id)
    .bind(audit.project_id)
    .bind(audit.actor_id)
    .bind(audit.session_id)
    .bind(audit.operation_id)
    .bind(audit.operation_id.unwrap_or_else(Uuid::new_v4))
    .bind(audit.target_type)
    .bind(audit.target_id)
    .bind(audit.target_version)
    .bind(audit.action)
    .bind(audit.result)
    .bind(audit.reason)
    .bind(audit.at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) struct OutboxWrite<'a> {
    pub workspace_id: Uuid,
    /// `None` marks a fact about an object that belongs to the workspace itself.
    pub project_id: Option<Uuid>,
    pub actor_id: Uuid,
    pub session_id: Option<Uuid>,
    pub operation_id: Uuid,
    pub at: OffsetDateTime,
    pub facts: &'a [Fact<'a>],
}

pub(crate) async fn insert_facts(
    tx: &mut Transaction<'_, Postgres>,
    write: OutboxWrite<'_>,
) -> Result<(), sqlx::Error> {
    for fact in write.facts {
        let position: i64 = sqlx::query_scalar(
            "UPDATE aw.workspace_clocks SET high_water = high_water + 1
             WHERE workspace_id = $1 RETURNING high_water",
        )
        .bind(write.workspace_id)
        .fetch_one(&mut **tx)
        .await?;
        let payload = json!({ "change": fact.change });
        sqlx::query(
            "INSERT INTO aw.outbox_events (
                workspace_id, event_position, event_id, event_type, schema_version, project_id,
                aggregate_type, aggregate_id, aggregate_version, actor_principal_id, session_id,
                operation_id, correlation_id, occurred_at, payload
             ) VALUES ($1, $2, $3, $4, 1, $5, $6, $7, $8, $9, $10, $11, $11, $12, $13)",
        )
        .bind(write.workspace_id)
        .bind(position)
        .bind(Uuid::new_v4())
        .bind(fact.event_type)
        .bind(write.project_id)
        .bind(fact.aggregate_type)
        .bind(fact.aggregate_id)
        .bind(fact.aggregate_version)
        .bind(write.actor_id)
        .bind(write.session_id)
        .bind(write.operation_id)
        .bind(write.at)
        .bind(payload)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("SELECT pg_notify('aw_outbox', $1)")
        .bind(write.workspace_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
