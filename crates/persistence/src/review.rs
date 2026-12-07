//! Review requests and immutable verdicts. Reviewer kind comes from the principal.

use aw_application::{
    operation::OperationKind,
    review::{RequestReview, ReviewEvidence, ReviewStore, SubmitReview},
    task::{TaskConflict, TaskFailure, TaskOutcome},
};
use aw_domain::{
    identity::{Action, PrincipalKind},
    review::{self, PolicyGate, ReviewerKind},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::mutate::{self, Mutation};
use crate::task;

#[derive(Clone)]
pub struct ReviewAdapter {
    pool: PgPool,
}

impl ReviewAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn uuid_of(id: [u8; 16]) -> Uuid {
    Uuid::from_bytes(id)
}

fn policy_of(value: &Value) -> PolicyGate {
    let list = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    PolicyGate {
        require_review: value
            .get("require_review")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allowed: list("allowed_reviewer_kinds"),
        checks: list("required_check_ids"),
        critical: value
            .get("critical")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        architecture: value
            .get("architecture")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

async fn actor(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> Result<Value, TaskFailure> {
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, owner_principal_id FROM aw.principals
         WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((kind, owner)) = row else {
        return Ok(Value::Null);
    };
    let mut value = json!({"principal_id": principal_id.to_string(), "kind": kind});
    if let Some(owner) = owner {
        value["owner_id"] = json!(owner.to_string());
    }
    Ok(value)
}

struct TaskSnap {
    project_id: Uuid,
    state: String,
    revision: i64,
    current_result_id: Option<Uuid>,
    review_policy: Value,
}

async fn lock_task(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<Option<TaskSnap>, TaskFailure> {
    let row = sqlx::query(
        "SELECT project_id, state, revision, current_result_id, review_policy
         FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2 FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(TaskSnap {
        project_id: row.try_get(0).map_err(task::unavailable)?,
        state: row.try_get(1).map_err(task::unavailable)?,
        revision: row.try_get(2).map_err(task::unavailable)?,
        current_result_id: row.try_get(3).map_err(task::unavailable)?,
        review_policy: row.try_get(4).map_err(task::unavailable)?,
    }))
}

async fn held(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<bool, TaskFailure> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM aw.task_holds
         WHERE workspace_id = $1 AND task_id = $2 AND cleared_at IS NULL)",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)
}

fn criteria(value: &Value) -> Vec<String> {
    value
        .get("criteria_ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

struct ReviewView<'a> {
    review_id: Uuid,
    task_id: Uuid,
    result_id: Uuid,
    current_result: Option<Uuid>,
    status: &'a str,
    criteria_ids: &'a [String],
    requested_by: Uuid,
    requested_at: OffsetDateTime,
    reviewer: Option<(Uuid, String, OffsetDateTime, String, String)>,
    evidence: Vec<Value>,
}

async fn review_body(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    review: ReviewView<'_>,
) -> Result<Value, TaskFailure> {
    let ReviewView {
        review_id,
        task_id,
        result_id,
        current_result,
        status,
        criteria_ids,
        requested_by,
        requested_at,
        reviewer,
        evidence,
    } = review;
    let mut body = json!({
        "review_id": review_id.to_string(),
        "task_id": task_id.to_string(),
        "result_id": result_id.to_string(),
        "revision": "1",
        "status": status,
        "criteria_ids": criteria_ids,
        "requested_by": actor(tx, workspace_id, requested_by).await?,
        "created_at": task::format_ts(requested_at),
        "validity": if current_result == Some(result_id) { "current" } else { "obsolete" },
    });
    if let Some((reviewer_id, kind, reviewed_at, verdict, findings)) = reviewer {
        body["author"] = actor(tx, workspace_id, reviewer_id).await?;
        body["reviewer_id"] = json!(reviewer_id.to_string());
        body["kind"] = json!(kind);
        body["reviewed_at"] = json!(task::format_ts(reviewed_at));
        body["verdict"] = json!(verdict);
        body["findings"] = json!(findings);
        body["evidence"] = json!(evidence);
    }
    Ok(body)
}

fn check_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 100
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

impl ReviewStore for ReviewAdapter {
    async fn request_review(&self, command: RequestReview) -> Result<TaskOutcome, TaskFailure> {
        if command.criteria_ids.len() > 100
            || command.criteria_ids.iter().any(|item| !check_name(item))
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.context_version.len() < 16 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let result_id = uuid_of(command.result_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::RequestTaskReview.as_str(),
            &json!({
                "context_version": command.context_version,
                "criteria_ids": command.criteria_ids,
                "expected_revision": command.expected_revision,
                "result_id": result_id.to_string(),
                "task_id": task_id.to_string(),
            }),
        )?;
        let (mut tx, access, at, epoch) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let Some(snap) = lock_task(&mut tx, workspace_id, task_id).await? else {
            return Err(TaskFailure::NotFound);
        };
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                snap.project_id,
                Action::TasksReview,
                at,
            )
            .await?,
        )?;
        if held(&mut tx, workspace_id, task_id).await? {
            return Err(TaskFailure::Conflict(TaskConflict::SchedulingHeld));
        }
        if snap.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if snap.current_result_id != Some(result_id) {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        if !matches!(snap.state.as_str(), "working" | "review") {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let knowledge = crate::knowledge::knowledge_context(
            &mut tx,
            &access,
            workspace_id,
            task_id,
            snap.project_id,
            at,
        )
        .await?;
        let current = task::context_version(task_id, snap.revision, epoch, &knowledge.material);
        if current != command.context_version {
            return Err(TaskFailure::Conflict(TaskConflict::ContextStale));
        }
        if let Some(ownership) = &command.ownership {
            let lease: Option<(Uuid, Uuid, i64, Uuid)> = sqlx::query_as(
                "SELECT l.lease_id, l.attempt_id, l.generation, a.owner_principal_id
                 FROM aw.task_leases l
                 JOIN aw.task_attempts a ON a.workspace_id = l.workspace_id AND a.attempt_id = l.attempt_id
                 WHERE l.workspace_id = $1 AND l.task_id = $2 AND l.ended_at IS NULL",
            )
            .bind(workspace_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            let Some((lease_id, attempt_id, generation, owner)) = lease else {
                return Err(TaskFailure::Conflict(TaskConflict::StaleFence));
            };
            if owner != access.principal_id
                || lease_id.as_bytes() != ownership.lease_id.as_slice()
                || attempt_id.as_bytes() != ownership.attempt_id.as_slice()
                || generation != ownership.generation
            {
                return Err(TaskFailure::Conflict(TaskConflict::StaleFence));
            }
        }
        let review_kind = match access.kind {
            PrincipalKind::Human => "human",
            PrincipalKind::Agent => "agent",
            PrincipalKind::Service => return Err(TaskFailure::PermissionDenied),
        };
        let review_id = Uuid::new_v4();
        let mut snapshot = snap.review_policy.clone();
        snapshot["criteria_ids"] = json!(command.criteria_ids);
        sqlx::query(
            "INSERT INTO aw.reviews (
                workspace_id, review_id, task_id, result_id, requested_by_principal_id,
                review_kind, state, policy_snapshot, requested_at
             ) VALUES ($1,$2,$3,$4,$5,$6,'requested',$7,$8)",
        )
        .bind(workspace_id)
        .bind(review_id)
        .bind(task_id)
        .bind(result_id)
        .bind(access.principal_id)
        .bind(review_kind)
        .bind(&snapshot)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if snap.state == "working" {
            end_execution(&mut tx, workspace_id, task_id, at).await?;
            sqlx::query(
                "UPDATE aw.tasks SET state = 'review', revision = revision + 1, updated_at = $3
                 WHERE workspace_id = $1 AND task_id = $2",
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
        }
        let body = review_body(
            &mut tx,
            workspace_id,
            ReviewView {
                review_id,
                task_id,
                result_id,
                current_result: Some(result_id),
                status: "requested",
                criteria_ids: &command.criteria_ids,
                requested_by: access.principal_id,
                requested_at: at,
                reviewer: None,
                evidence: Vec::new(),
            },
        )
        .await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::RequestTaskReview,
                fingerprint: &digest,
                target_type: "review",
                target_id: review_id,
                project_id: Some(snap.project_id),
                status: 201,
                body,
                succeeded: true,
                action: "tasks.review",
                version: 1,
                reason: None,
                event_type: Some("review.requested"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn submit_review(&self, command: SubmitReview) -> Result<TaskOutcome, TaskFailure> {
        if !matches!(
            command.verdict.as_str(),
            "approved" | "changes_requested" | "rejected"
        ) || command.findings.is_empty()
            || command.findings.chars().count() > 16_000
            || command.findings.contains('\0')
            || command.evidence.len() > 100
        {
            return Err(TaskFailure::InvalidRequest);
        }
        for item in &command.evidence {
            if !check_name(&item.check_id)
                || !matches!(
                    item.status.as_str(),
                    "reported" | "verified" | "not_run" | "failed" | "unknown"
                )
            {
                return Err(TaskFailure::InvalidRequest);
            }
            if item.status == "verified" && item.link.is_none() {
                return Err(TaskFailure::Unprocessable("invalid_reference"));
            }
        }
        let workspace_id = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let review_id = uuid_of(command.review_id);
        let result_id = uuid_of(command.result_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::SubmitTaskReview.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "expected_task_revision": command.expected_task_revision,
                "findings": command.findings,
                "result_id": result_id.to_string(),
                "review_id": review_id.to_string(),
                "verdict": command.verdict,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if command.expected_revision != 1 {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let Some(snap) = lock_task(&mut tx, workspace_id, task_id).await? else {
            return Err(TaskFailure::NotFound);
        };
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                snap.project_id,
                Action::TasksReview,
                at,
            )
            .await?,
        )?;
        if held(&mut tx, workspace_id, task_id).await? {
            return Err(TaskFailure::Conflict(TaskConflict::SchedulingHeld));
        }
        if snap.revision != command.expected_task_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let row = sqlx::query(
            "SELECT result_id, state, policy_snapshot, requested_by_principal_id, requested_at
             FROM aw.reviews
             WHERE workspace_id = $1 AND review_id = $2 AND task_id = $3
             FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(review_id)
        .bind(task_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some(row) = row else {
            return Err(TaskFailure::NotFound);
        };
        let stored_result: Uuid = row.try_get(0).map_err(task::unavailable)?;
        let state: String = row.try_get(1).map_err(task::unavailable)?;
        let snapshot: Value = row.try_get(2).map_err(task::unavailable)?;
        let requested_by: Uuid = row.try_get(3).map_err(task::unavailable)?;
        let requested_at: OffsetDateTime = row.try_get(4).map_err(task::unavailable)?;
        if state != "requested" {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        if stored_result != result_id {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let kind = match access.kind {
            PrincipalKind::Human => ReviewerKind::Human,
            PrincipalKind::Agent => ReviewerKind::Agent,
            PrincipalKind::Service => return Err(TaskFailure::PermissionDenied),
        };
        if !review::reviewer_may_submit(&policy_of(&snapshot), kind) {
            return Err(TaskFailure::PermissionDenied);
        }
        let author: Option<Uuid> = sqlx::query_scalar(
            "SELECT published_by_principal_id FROM aw.task_results
             WHERE workspace_id = $1 AND task_id = $2 AND result_id = $3",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(result_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if author == Some(access.principal_id) {
            return Err(TaskFailure::PermissionDenied);
        }
        let mut proven = Vec::with_capacity(command.evidence.len());
        for item in &command.evidence {
            proven.push(verified_columns(&mut tx, workspace_id, item).await?);
        }
        let findings = json!({"text": command.findings});
        sqlx::query(
            "UPDATE aw.reviews
             SET reviewer_principal_id = $3, review_kind = $4, state = 'completed', verdict = $5,
                 findings = $6, resolved_at = $7
             WHERE workspace_id = $1 AND review_id = $2 AND state = 'requested'",
        )
        .bind(workspace_id)
        .bind(review_id)
        .bind(access.principal_id)
        .bind(kind.as_str())
        .bind(&command.verdict)
        .bind(&findings)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let mut evidence_body = Vec::new();
        for (item, (git_link, artifact)) in command.evidence.iter().zip(proven) {
            let evidence_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO aw.review_evidence (
                    workspace_id, evidence_id, review_id, status, check_name, git_link_id,
                    artifact_version_id, recorded_at
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
            )
            .bind(workspace_id)
            .bind(evidence_id)
            .bind(review_id)
            .bind(&item.status)
            .bind(&item.check_id)
            .bind(git_link)
            .bind(artifact)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            let mut entry = json!({"check_id": item.check_id, "status": item.status});
            if let Some(link) = &item.link {
                entry["link"] = json!({"kind": link.kind, "id": uuid_of(link.id).to_string()});
            }
            evidence_body.push(entry);
        }
        let criteria_ids = criteria(&snapshot);
        let body = review_body(
            &mut tx,
            workspace_id,
            ReviewView {
                review_id,
                task_id,
                result_id,
                current_result: snap.current_result_id,
                status: "completed",
                criteria_ids: &criteria_ids,
                requested_by,
                requested_at,
                reviewer: Some((
                    access.principal_id,
                    kind.as_str().to_owned(),
                    at,
                    command.verdict.clone(),
                    command.findings.clone(),
                )),
                evidence: evidence_body,
            },
        )
        .await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::SubmitTaskReview,
                fingerprint: &digest,
                target_type: "review",
                target_id: review_id,
                project_id: Some(snap.project_id),
                status: 200,
                body,
                succeeded: true,
                action: "tasks.review",
                version: 1,
                reason: None,
                event_type: Some("review.completed"),
                change: "updated",
            },
            at,
        )
        .await
    }
}

async fn verified_columns(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    item: &ReviewEvidence,
) -> Result<(Option<Uuid>, Option<Uuid>), TaskFailure> {
    if item.status != "verified" {
        return Ok(link_columns(item));
    }
    let Some(link) = &item.link else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    let id = uuid_of(link.id);
    match link.kind.as_str() {
        "git_link" => {
            let status: Option<String> = sqlx::query_scalar(
                "SELECT verification_status FROM aw.git_links
                 WHERE workspace_id = $1 AND git_link_id = $2",
            )
            .bind(workspace_id)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(task::unavailable)?;
            if status.as_deref() != Some("verified") {
                return Err(TaskFailure::Unprocessable("invalid_reference"));
            }
            Ok((Some(id), None))
        }
        "artifact" | "artifact_version" => {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1 FROM aw.artifact_versions
                    WHERE workspace_id = $1 AND artifact_version_id = $2
                 )",
            )
            .bind(workspace_id)
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(task::unavailable)?;
            if !exists {
                return Err(TaskFailure::Unprocessable("invalid_reference"));
            }
            Ok((None, Some(id)))
        }
        _ => Err(TaskFailure::Unprocessable("invalid_reference")),
    }
}

async fn end_execution(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    let lease: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT lease_id, attempt_id FROM aw.task_leases
         WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((lease_id, attempt_id)) = lease else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE aw.resource_locks AS held
         SET released_at = $3
         WHERE held.workspace_id = $1 AND held.lease_id = $2 AND held.released_at IS NULL
           AND NOT EXISTS (
             SELECT 1 FROM aw.resource_quarantines quarantine
             WHERE quarantine.workspace_id = held.workspace_id
               AND quarantine.resource_claim_id = held.resource_claim_id
               AND quarantine.released_at IS NULL
           )",
    )
    .bind(workspace_id)
    .bind(lease_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    sqlx::query(
        "UPDATE aw.task_leases
         SET state = 'released', ended_at = $3, end_reason = 'review_requested'
         WHERE workspace_id = $1 AND lease_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(lease_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    sqlx::query(
        "UPDATE aw.task_attempts SET ended_at = $3, end_reason = 'review_requested'
         WHERE workspace_id = $1 AND attempt_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(attempt_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

fn link_columns(item: &ReviewEvidence) -> (Option<Uuid>, Option<Uuid>) {
    let Some(link) = &item.link else {
        return (None, None);
    };
    let id = uuid_of(link.id);
    if link.kind == "artifact" || link.kind == "artifact_version" {
        (None, Some(id))
    } else if link.kind == "git_link" {
        (Some(id), None)
    } else {
        (None, None)
    }
}
