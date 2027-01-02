//! Deterministic recovery package reconciliation persistence.
//!
//! Per ADR-0011 (D6 A) and `RECOVERY-SPEC.md`:
//! - `reconcileTaskRecovery` requires human `recovery.reconcile`, matching recovery
//!   revision, task state `worker_lost`, the task's current recovery package, an ended
//!   attempt with no live exclusive lease, and strict fail-closed re-evaluation of
//!   current authorized evidence.
//! - Lock order: `workspace_clocks -> tasks -> projects -> recovery_packages -> task_attempts`.

use std::path::Path;

use aw_application::task::ReconcileTaskRecovery;

use super::*;
use crate::local_store::{self, StoreError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReconcileVerdict {
    Ready,
    Blocked(TaskConflict),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReconcileEvidence<'a> {
    pub has_unfinished_external_op: bool,
    pub has_active_quarantine: bool,
    pub completeness: &'a str,
    pub allow_partial_recovery_restart: bool,
    pub has_checkpoint: bool,
    pub has_verified_component: bool,
    pub has_incomplete_component: bool,
    pub artifacts_intact: bool,
}

/// Fail-closed reconciliation predicate per ADR-0011 (D6 A).
pub(crate) fn evaluate_reconcile(evidence: &ReconcileEvidence<'_>) -> ReconcileVerdict {
    if evidence.has_unfinished_external_op {
        return ReconcileVerdict::Blocked(TaskConflict::ExternalUnknown);
    }
    if evidence.has_active_quarantine {
        return ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked);
    }
    match evidence.completeness {
        "complete" => {
            if !evidence.has_incomplete_component && evidence.artifacts_intact {
                ReconcileVerdict::Ready
            } else {
                ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
            }
        }
        "partial" => {
            if evidence.allow_partial_recovery_restart
                && (evidence.has_checkpoint || evidence.has_verified_component)
                && evidence.artifacts_intact
            {
                ReconcileVerdict::Ready
            } else {
                ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
            }
        }
        _ => ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked),
    }
}

pub(super) async fn reconcile_task_recovery(
    pool: &PgPool,
    artifact_root: Option<&Path>,
    command: ReconcileTaskRecovery,
) -> Result<TaskOutcome, TaskFailure> {
    let reason = reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let task_id = uuid_of(command.task_id);
    let recovery_id = uuid_of(command.recovery_id);

    let digest = reconcile_digest(task_id, recovery_id, command.expected_revision, reason)?;

    // 1. workspace_clocks lock
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;

    // 2. tasks lock
    type TaskRow = (Uuid, String, Option<Uuid>, Option<OffsetDateTime>, Value);
    let task: Option<TaskRow> = sqlx::query_as(
        "SELECT project_id, state, current_recovery_id, archived_at, task_scope
         FROM aw.tasks
         WHERE workspace_id = $1 AND task_id = $2
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((project_id, task_state, current_recovery_id, archived_at, task_scope)) = task else {
        return Err(TaskFailure::NotFound);
    };

    // 3. projects lock
    let allow_partial_recovery_restart: Option<bool> = sqlx::query_scalar(
        "SELECT allow_partial_recovery_restart
         FROM aw.projects
         WHERE workspace_id = $1 AND project_id = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some(allow_partial_recovery_restart) = allow_partial_recovery_restart else {
        return Err(TaskFailure::NotFound);
    };

    // Auth + project visibility gate
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::RecoveryReconcile,
            at,
        )
        .await?,
    )?;
    if access.kind != PrincipalKind::Human {
        return Err(TaskFailure::PermissionDenied);
    }
    if let Some(token_id) = access.token_id {
        let ceiling: Option<Value> = sqlx::query_scalar(
            "SELECT permission_ceiling
             FROM aw.api_tokens
             WHERE workspace_id = $1 AND api_token_id = $2 AND principal_id = $3",
        )
        .bind(workspace_id)
        .bind(token_id)
        .bind(access.principal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let ceiling = ceiling.ok_or(TaskFailure::InvalidCredential)?;
        if !disclosure::action_list_only(&ceiling) {
            return Err(TaskFailure::PermissionDenied);
        }
    }
    if archived_at.is_some() || task_scope != json!({}) {
        return Err(TaskFailure::NotFound);
    }

    // Idempotency replay after auth + visibility
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }

    // 4. recovery_packages lock
    type RecoveryRow = (Uuid, Option<Uuid>, String, String, i64);
    let recovery: Option<RecoveryRow> = sqlx::query_as(
        "SELECT attempt_id, checkpoint_id, state, completeness, revision
         FROM aw.recovery_packages
         WHERE workspace_id = $1 AND task_id = $2 AND recovery_package_id = $3
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(recovery_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((attempt_id, checkpoint_id, recovery_state, completeness, recovery_revision)) =
        recovery
    else {
        return Err(TaskFailure::NotFound);
    };

    // 5. task_attempts lock
    let ended_at: Option<Option<OffsetDateTime>> = sqlx::query_scalar(
        "SELECT ended_at
         FROM aw.task_attempts
         WHERE workspace_id = $1 AND task_id = $2 AND attempt_id = $3
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(attempt_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some(ended_at) = ended_at else {
        return Err(TaskFailure::Unavailable);
    };

    let has_live_lease: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM aw.task_leases
            WHERE workspace_id = $1
              AND (task_id = $2 OR attempt_id = $3)
              AND state = 'active'
         )",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(attempt_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;

    // Revision & structural preconditions (no package mutation on failure).
    if recovery_revision != command.expected_revision {
        let failure = TaskFailure::Conflict(TaskConflict::Revision);
        return commit_reconcile(
            tx,
            &access,
            ReconcileCommit {
                workspace_id,
                project_id,
                operation_id,
                fingerprint: &digest,
                recovery_id,
                recovery_revision,
                status: failure.status(),
                body: failure_body(failure),
                succeeded: false,
                reason,
                facts: Vec::new(),
                at,
            },
        )
        .await;
    }

    if task_state != "worker_lost"
        || current_recovery_id != Some(recovery_id)
        || matches!(recovery_state.as_str(), "claimed" | "closed")
        || ended_at.is_none()
        || has_live_lease
    {
        let failure = TaskFailure::Conflict(TaskConflict::RecoveryBlocked);
        return commit_reconcile(
            tx,
            &access,
            ReconcileCommit {
                workspace_id,
                project_id,
                operation_id,
                fingerprint: &digest,
                recovery_id,
                recovery_revision,
                status: failure.status(),
                body: failure_body(failure),
                succeeded: false,
                reason,
                facts: Vec::new(),
                at,
            },
        )
        .await;
    }

    // Re-evaluate current authorized evidence (fail-closed).
    let has_unfinished_external_op: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1
            FROM aw.external_operations eo
            WHERE eo.workspace_id = $1
              AND eo.state IN ('pending', 'dispatching', 'acknowledged', 'unknown')
              AND (
                  eo.task_id = $2
                  OR EXISTS (
                      SELECT 1
                      FROM aw.recovery_external_operations reo
                      WHERE reo.workspace_id = eo.workspace_id
                        AND reo.recovery_package_id = $3
                        AND reo.external_operation_id = eo.external_operation_id
                  )
              )
         )",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(recovery_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;

    let has_active_quarantine: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1
            FROM aw.resource_quarantines
            WHERE workspace_id = $1
              AND task_id = $2
              AND released_at IS NULL
         )",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;

    let components: Vec<(String, Option<String>, Option<Uuid>)> = sqlx::query_as(
        "SELECT status, target_type, target_id
         FROM aw.recovery_components
         WHERE workspace_id = $1 AND recovery_package_id = $2",
    )
    .bind(workspace_id)
    .bind(recovery_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;

    let has_incomplete_component = components
        .iter()
        .any(|(status, _, _)| !matches!(status.as_str(), "verified" | "reported"));
    let has_verified_component = components.iter().any(|(status, _, _)| status == "verified");
    let verified_artifact_ids: Vec<Uuid> = components
        .iter()
        .filter_map(|(status, target_type, target_id)| {
            if status == "verified" && target_type.as_deref() == Some("artifact") {
                *target_id
            } else {
                None
            }
        })
        .collect();

    let artifacts_intact = verify_recovery_artifacts(
        &mut tx,
        &access,
        workspace_id,
        recovery_id,
        checkpoint_id,
        &verified_artifact_ids,
        artifact_root,
        at,
    )
    .await?;

    let verdict = evaluate_reconcile(&ReconcileEvidence {
        has_unfinished_external_op,
        has_active_quarantine,
        completeness: &completeness,
        allow_partial_recovery_restart,
        has_checkpoint: checkpoint_id.is_some(),
        has_verified_component,
        has_incomplete_component,
        artifacts_intact,
    });

    match verdict {
        ReconcileVerdict::Blocked(conflict) => {
            let (effective_revision, facts) =
                if matches!(recovery_state.as_str(), "preparing" | "ready") {
                    let next_rev: i64 = sqlx::query_scalar(
                        "UPDATE aw.recovery_packages
                         SET state = 'blocked', revision = revision + 1, updated_at = $4
                         WHERE workspace_id = $1 AND task_id = $2 AND recovery_package_id = $3
                         RETURNING revision",
                    )
                    .bind(workspace_id)
                    .bind(task_id)
                    .bind(recovery_id)
                    .bind(at)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                    (
                        next_rev,
                        vec![(
                            "recovery.changed",
                            "recovery",
                            recovery_id,
                            next_rev,
                            "updated",
                        )],
                    )
                } else {
                    (recovery_revision, Vec::new())
                };

            let failure = TaskFailure::Conflict(conflict);
            commit_reconcile(
                tx,
                &access,
                ReconcileCommit {
                    workspace_id,
                    project_id,
                    operation_id,
                    fingerprint: &digest,
                    recovery_id,
                    recovery_revision: effective_revision,
                    status: failure.status(),
                    body: failure_body(failure),
                    succeeded: false,
                    reason,
                    facts,
                    at,
                },
            )
            .await
        }
        ReconcileVerdict::Ready => {
            let next_recovery_revision: i64 = sqlx::query_scalar(
                "UPDATE aw.recovery_packages
                 SET state = 'ready', revision = revision + 1, updated_at = $4
                 WHERE workspace_id = $1 AND task_id = $2 AND recovery_package_id = $3
                 RETURNING revision",
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(recovery_id)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;

            let next_task_revision: i64 = sqlx::query_scalar(
                "UPDATE aw.tasks
                 SET state = 'available_for_recovery', revision = revision + 1, updated_at = $3
                 WHERE workspace_id = $1 AND task_id = $2
                 RETURNING revision",
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;

            sqlx::query(
                "UPDATE aw.jobs
                 SET state = 'cancelled', finished_at = $3, claim_id = NULL, claim_expires_at = NULL
                 WHERE workspace_id = $1
                   AND job_kind = 'task_recovery'
                   AND dedup_key = $2
                   AND state IN ('ready', 'running')",
            )
            .bind(workspace_id)
            .bind(attempt_id.to_string())
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;

            let body = recovery_body(&mut tx, workspace_id, task_id, recovery_id).await?;
            commit_reconcile(
                tx,
                &access,
                ReconcileCommit {
                    workspace_id,
                    project_id,
                    operation_id,
                    fingerprint: &digest,
                    recovery_id,
                    recovery_revision: next_recovery_revision,
                    status: 200,
                    body,
                    succeeded: true,
                    reason,
                    facts: vec![
                        (
                            "recovery.changed",
                            "recovery",
                            recovery_id,
                            next_recovery_revision,
                            "updated",
                        ),
                        (
                            "task.changed",
                            "task",
                            task_id,
                            next_task_revision,
                            "updated",
                        ),
                    ],
                    at,
                },
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn verify_recovery_artifacts(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    recovery_id: Uuid,
    checkpoint_id: Option<Uuid>,
    verified_artifact_ids: &[Uuid],
    artifact_root: Option<&Path>,
    at: OffsetDateTime,
) -> Result<bool, TaskFailure> {
    let mut version_ids: Vec<Uuid> = Vec::new();
    if let Some(cp_id) = checkpoint_id {
        let cp_versions: Vec<Uuid> = sqlx::query_scalar(
            "SELECT artifact_version_id
             FROM aw.checkpoint_artifacts
             WHERE workspace_id = $1 AND checkpoint_id = $2",
        )
        .bind(workspace_id)
        .bind(cp_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        version_ids.extend(cp_versions);
    }

    let salvage_versions: Vec<Uuid> = sqlx::query_scalar(
        "SELECT artifact_version_id
         FROM aw.salvage_proposals
         WHERE workspace_id = $1 AND recovery_package_id = $2 AND state = 'accepted'",
    )
    .bind(workspace_id)
    .bind(recovery_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    version_ids.extend(salvage_versions);

    for version_id in version_ids {
        if !verify_artifact_version(tx, access, workspace_id, version_id, artifact_root, at).await?
        {
            return Ok(false);
        }
    }

    for &artifact_id in verified_artifact_ids {
        if !verify_artifact_has_intact_version(
            tx,
            access,
            workspace_id,
            artifact_id,
            artifact_root,
            at,
        )
        .await?
        {
            return Ok(false);
        }
    }

    Ok(true)
}

async fn verify_artifact_version(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    artifact_version_id: Uuid,
    artifact_root: Option<&Path>,
    at: OffsetDateTime,
) -> Result<bool, TaskFailure> {
    type VersionRow = (Option<Uuid>, bool, bool, Vec<u8>, i64);
    let row: Option<VersionRow> = sqlx::query_as(
        "SELECT a.project_id, a.archived_at IS NOT NULL, v.withdrawn_at IS NOT NULL,
                v.sha256, v.byte_count
         FROM aw.artifact_versions v
         JOIN aw.artifacts a
           ON a.workspace_id = v.workspace_id AND a.artifact_id = v.artifact_id
         WHERE v.workspace_id = $1 AND v.artifact_version_id = $2
         FOR SHARE OF v, a",
    )
    .bind(workspace_id)
    .bind(artifact_version_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((project_id, archived, withdrawn, sha, byte_count)) = row else {
        return Ok(false);
    };
    if archived || withdrawn {
        return Ok(false);
    }
    let gate = disclosure::gate_scope(
        tx,
        access,
        workspace_id,
        project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?;
    if gate != Gate::Allowed {
        return Ok(false);
    }
    verify_blob_bytes(tx, workspace_id, &sha, byte_count, artifact_root).await
}

async fn verify_artifact_has_intact_version(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    artifact_id: Uuid,
    artifact_root: Option<&Path>,
    at: OffsetDateTime,
) -> Result<bool, TaskFailure> {
    let artifact: Option<(Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT project_id, archived_at IS NOT NULL
         FROM aw.artifacts
         WHERE workspace_id = $1 AND artifact_id = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((project_id, archived)) = artifact else {
        return Ok(false);
    };
    if archived {
        return Ok(false);
    }
    let gate = disclosure::gate_scope(
        tx,
        access,
        workspace_id,
        project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?;
    if gate != Gate::Allowed {
        return Ok(false);
    }
    let versions: Vec<(Vec<u8>, i64)> = sqlx::query_as(
        "SELECT sha256, byte_count
         FROM aw.artifact_versions
         WHERE workspace_id = $1 AND artifact_id = $2 AND withdrawn_at IS NULL
         ORDER BY version DESC
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (sha, byte_count) in versions {
        if verify_blob_bytes(tx, workspace_id, &sha, byte_count, artifact_root).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn verify_blob_bytes(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    sha: &[u8],
    byte_count: i64,
    artifact_root: Option<&Path>,
) -> Result<bool, TaskFailure> {
    let blob: Option<(String, i64)> = sqlx::query_as(
        "SELECT state, byte_count
         FROM aw.artifact_blobs
         WHERE workspace_id = $1 AND sha256 = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(sha)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((blob_state, blob_bytes)) = blob else {
        return Ok(false);
    };
    if blob_state != "available" || blob_bytes != byte_count {
        return Ok(false);
    }
    if let Some(root) = artifact_root {
        let Ok(expect_len) = u64::try_from(byte_count) else {
            return Ok(false);
        };
        let Ok(key) = local_store::blob_key(workspace_id, &hex_encode(sha)) else {
            return Ok(false);
        };
        match local_store::read_digest(root, &key, sha, expect_len) {
            Ok(_) => return Ok(true),
            // On non-Linux hosts `local_store` refuses OS-unconfined disk reads;
            // the DB `artifact_blobs.state = 'available'` and `byte_count` checks still hold.
            Err(StoreError::Unverified) => {}
            Err(
                StoreError::Mismatch
                | StoreError::Rejected
                | StoreError::TooLarge
                | StoreError::Failed("read-meta")
                | StoreError::Failed("open")
                | StoreError::Failed("open-meta")
                | StoreError::Failed("read"),
            ) => return Ok(false),
            Err(_) => return Err(TaskFailure::Unavailable),
        }
    }
    Ok(true)
}

struct ReconcileCommit<'a> {
    workspace_id: Uuid,
    project_id: Uuid,
    operation_id: Uuid,
    fingerprint: &'a [u8],
    recovery_id: Uuid,
    recovery_revision: i64,
    status: u16,
    body: Value,
    succeeded: bool,
    reason: &'a str,
    facts: Vec<FactRow>,
    at: OffsetDateTime,
}

async fn commit_reconcile(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    commit: ReconcileCommit<'_>,
) -> Result<TaskOutcome, TaskFailure> {
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id: commit.workspace_id,
            actor_id: access.principal_id,
            operation_id: commit.operation_id,
            kind: OperationKind::ReconcileTaskRecovery,
            fingerprint: commit.fingerprint,
            target_type: "recovery",
            target_id: commit.recovery_id,
            status: i32::from(commit.status),
            body: &commit.body,
            succeeded: commit.succeeded,
            at: commit.at,
        },
    )
    .await
    .map_err(unavailable)?;
    outbox::insert_audit(
        &mut tx,
        Audit {
            workspace_id: commit.workspace_id,
            project_id: Some(commit.project_id),
            actor_id: access.principal_id,
            session_id: None,
            operation_id: Some(commit.operation_id),
            target_type: "recovery",
            target_id: commit.recovery_id,
            target_version: commit.recovery_revision,
            action: Action::RecoveryReconcile.scope(),
            result: if commit.succeeded {
                "succeeded"
            } else {
                "denied"
            },
            reason: Some(commit.reason),
            at: commit.at,
        },
    )
    .await
    .map_err(unavailable)?;
    if !commit.facts.is_empty() {
        let facts = outbox_facts(&commit.facts);
        outbox::insert_facts(
            &mut tx,
            outbox::OutboxWrite {
                workspace_id: commit.workspace_id,
                project_id: Some(commit.project_id),
                actor_id: access.principal_id,
                session_id: None,
                operation_id: commit.operation_id,
                at: commit.at,
                facts: &facts,
            },
        )
        .await
        .map_err(unavailable)?;
    }
    let body_json = serde_json::to_string(&commit.body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: commit.status,
        body_json,
        replay: false,
    })
}

fn reconcile_digest(
    task_id: Uuid,
    recovery_id: Uuid,
    expected_revision: i64,
    reason: &str,
) -> Result<[u8; 32], TaskFailure> {
    fingerprint(
        OperationKind::ReconcileTaskRecovery.as_str(),
        &json!({
            "expected_revision": expected_revision,
            "reason": reason,
            "recovery_id": recovery_id.to_string(),
            "task_id": task_id.to_string(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_digest_distinguishes_all_inputs() {
        let task_a = Uuid::from_bytes([1; 16]);
        let task_b = Uuid::from_bytes([2; 16]);
        let rec_a = Uuid::from_bytes([3; 16]);
        let rec_b = Uuid::from_bytes([4; 16]);

        let base = reconcile_digest(task_a, rec_a, 1, "verified").unwrap();
        assert_eq!(
            base,
            reconcile_digest(task_a, rec_a, 1, "verified").unwrap()
        );
        assert_ne!(
            base,
            reconcile_digest(task_b, rec_a, 1, "verified").unwrap()
        );
        assert_ne!(
            base,
            reconcile_digest(task_a, rec_b, 1, "verified").unwrap()
        );
        assert_ne!(
            base,
            reconcile_digest(task_a, rec_a, 2, "verified").unwrap()
        );
        assert_ne!(base, reconcile_digest(task_a, rec_a, 1, "other").unwrap());
    }

    #[test]
    fn evaluate_reconcile_predicate_matrix() {
        let base_complete = ReconcileEvidence {
            has_unfinished_external_op: false,
            has_active_quarantine: false,
            completeness: "complete",
            allow_partial_recovery_restart: false,
            has_checkpoint: true,
            has_verified_component: true,
            has_incomplete_component: false,
            artifacts_intact: true,
        };
        assert_eq!(evaluate_reconcile(&base_complete), ReconcileVerdict::Ready);

        // (1) Unfinished external op wins over everything else.
        let mut ext = base_complete;
        ext.has_unfinished_external_op = true;
        ext.has_active_quarantine = true;
        assert_eq!(
            evaluate_reconcile(&ext),
            ReconcileVerdict::Blocked(TaskConflict::ExternalUnknown)
        );

        // (2) Active quarantine blocks even complete packages.
        let mut quar = base_complete;
        quar.has_active_quarantine = true;
        assert_eq!(
            evaluate_reconcile(&quar),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        // (3) Unknown completeness always blocks, even with policy flag.
        let mut unk = base_complete;
        unk.completeness = "unknown";
        unk.allow_partial_recovery_restart = true;
        assert_eq!(
            evaluate_reconcile(&unk),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        // (4) Complete package fails closed on incomplete component or broken artifact.
        let mut incomplete_comp = base_complete;
        incomplete_comp.has_incomplete_component = true;
        assert_eq!(
            evaluate_reconcile(&incomplete_comp),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        let mut bad_art = base_complete;
        bad_art.artifacts_intact = false;
        assert_eq!(
            evaluate_reconcile(&bad_art),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        // (5) Partial package: requires allow_partial_recovery_restart + restart base + intact artifacts.
        let partial_base = ReconcileEvidence {
            has_unfinished_external_op: false,
            has_active_quarantine: false,
            completeness: "partial",
            allow_partial_recovery_restart: false,
            has_checkpoint: true,
            has_verified_component: false,
            has_incomplete_component: true,
            artifacts_intact: true,
        };
        assert_eq!(
            evaluate_reconcile(&partial_base),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        let mut partial_allowed = partial_base;
        partial_allowed.allow_partial_recovery_restart = true;
        assert_eq!(
            evaluate_reconcile(&partial_allowed),
            ReconcileVerdict::Ready
        );

        // Partial with verified component (no checkpoint) is allowed when flag is true.
        let mut partial_verified_comp = partial_allowed;
        partial_verified_comp.has_checkpoint = false;
        partial_verified_comp.has_verified_component = true;
        assert_eq!(
            evaluate_reconcile(&partial_verified_comp),
            ReconcileVerdict::Ready
        );

        // Partial without checkpoint OR verified component fails closed.
        let mut partial_no_base = partial_allowed;
        partial_no_base.has_checkpoint = false;
        partial_no_base.has_verified_component = false;
        assert_eq!(
            evaluate_reconcile(&partial_no_base),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );

        // Partial with withdrawn/broken artifact fails closed even when flag is true.
        let mut partial_bad_art = partial_allowed;
        partial_bad_art.artifacts_intact = false;
        assert_eq!(
            evaluate_reconcile(&partial_bad_art),
            ReconcileVerdict::Blocked(TaskConflict::RecoveryBlocked)
        );
    }
}
