//! Salvage proposal quarantine and verified-evidence decision persistence.
//!
//! Per ADR-0011 (D11 A):
//! - `proposeSalvage` writes an ACL-protected `aw.salvage_proposals` row in `proposed`.
//!   It never mutates the task, current checkpoint, result, lease, generation, or replacement work.
//!   Reported Git metadata stays `reported`.
//! - `decideSalvage` requires human `recovery.reconcile` with matching salvage and current
//!   recovery revisions. `rejected` leaves all evidence quarantined and canonical state unchanged.
//!   `accepted` requires an integrity-verified, currently readable artifact version and attaches it
//!   to `aw.recovery_components` as candidate recovery evidence under the current recovery package
//!   without applying patches or mutating canonical task work.

use std::path::Path;

use aw_application::task::{DecideSalvage, ProposeSalvage, SalvageDecisionKind, SalvageGit};

use super::*;
use crate::local_store::{self, StoreError};

const MAX_BRANCH_CHARS: usize = 200;
const MAX_DIRTY_PATHS: usize = 100;
const MAX_DIRTY_PATH_CHARS: usize = 1024;

pub(super) async fn propose_salvage(
    pool: &PgPool,
    command: ProposeSalvage,
) -> Result<TaskOutcome, TaskFailure> {
    let reason = reason_text(&command.reason)?;
    if let Some(git) = &command.git {
        validate_git(git)?;
    }
    let workspace_id = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let task_id = uuid_of(command.task_id);
    let path_recovery_id = uuid_of(command.path_recovery_id);
    let body_recovery_id = uuid_of(command.body_recovery_id);
    let artifact_id = uuid_of(command.artifact_id);
    let artifact_version_id = uuid_of(command.artifact_version_id);

    let digest = propose_digest(
        task_id,
        path_recovery_id,
        body_recovery_id,
        artifact_id,
        artifact_version_id,
        reason,
        command.git.as_ref(),
    )?;

    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let task: Option<(Uuid, Option<Uuid>, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT project_id, current_recovery_id, archived_at
         FROM aw.tasks
         WHERE workspace_id = $1 AND task_id = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((project_id, current_recovery_id, archived_at)) = task else {
        return Err(TaskFailure::NotFound);
    };

    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::RecoverySalvage,
            at,
        )
        .await?,
    )?;

    if archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }

    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }

    if path_recovery_id != body_recovery_id {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }

    let recovery: Option<(i64, String, Uuid, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT p.revision, p.state, a.owner_principal_id, a.ended_at
         FROM aw.recovery_packages p
         JOIN aw.task_attempts a
           ON a.workspace_id = p.workspace_id AND a.attempt_id = p.attempt_id
         WHERE p.workspace_id = $1 AND p.task_id = $2 AND p.recovery_package_id = $3
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(path_recovery_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((recovery_revision, recovery_state, former_owner, ended_at)) = recovery else {
        return Err(TaskFailure::NotFound);
    };

    // Only the former worker of the ended attempt may propose salvage.
    if former_owner != access.principal_id {
        return Err(TaskFailure::PermissionDenied);
    }

    // Must target the task's active current recovery package for an ended attempt.
    if current_recovery_id != Some(path_recovery_id)
        || recovery_state == "closed"
        || ended_at.is_none()
    {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }

    // Referenced artifact version must exist, not be archived/withdrawn, and be currently readable
    // by the proposer. Unverified or missing blob bytes stay quarantined for decideSalvage.
    let artifact: Option<(Option<Uuid>, bool, bool)> = sqlx::query_as(
        "SELECT a.project_id, a.archived_at IS NOT NULL, v.withdrawn_at IS NOT NULL
         FROM aw.artifact_versions v
         JOIN aw.artifacts a
           ON a.workspace_id = v.workspace_id AND a.artifact_id = v.artifact_id
         WHERE v.workspace_id = $1 AND v.artifact_id = $2 AND v.artifact_version_id = $3
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .bind(artifact_version_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((artifact_project_id, archived, withdrawn)) = artifact else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    if archived || withdrawn {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    match disclosure::gate_scope(
        &mut tx,
        &access,
        workspace_id,
        artifact_project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?
    {
        Gate::Allowed => {}
        Gate::Hidden => return Err(TaskFailure::Unprocessable("invalid_reference")),
        Gate::Denied => return Err(TaskFailure::PermissionDenied),
    }

    let git_link_id = if let Some(git) = &command.git {
        Some(
            insert_reported_git(
                &mut tx,
                workspace_id,
                project_id,
                task_id,
                access.principal_id,
                git,
                at,
            )
            .await?,
        )
    } else {
        None
    };

    let salvage_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.salvage_proposals (
            workspace_id, salvage_id, recovery_package_id, proposed_by_principal_id,
            artifact_version_id, git_link_id, expected_recovery_revision, revision,
            state, reason, proposed_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, 1, 'proposed', $8, $9)",
    )
    .bind(workspace_id)
    .bind(salvage_id)
    .bind(path_recovery_id)
    .bind(access.principal_id)
    .bind(artifact_version_id)
    .bind(git_link_id)
    .bind(recovery_revision)
    .bind(reason)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;

    let body = salvage_result_body(salvage_id, path_recovery_id, 1, "proposed");
    commit_salvage(
        tx,
        &access,
        SalvageCommit {
            workspace_id,
            project_id,
            operation_id,
            kind: OperationKind::ProposeSalvage,
            fingerprint: &digest,
            salvage_id,
            salvage_revision: 1,
            status: 201,
            body,
            succeeded: true,
            action: Action::RecoverySalvage.scope(),
            reason: Some(reason),
            facts: vec![(
                "recovery.changed",
                "recovery",
                path_recovery_id,
                recovery_revision,
                "updated",
            )],
            at,
        },
    )
    .await
}

pub(super) async fn decide_salvage(
    pool: &PgPool,
    artifact_root: Option<&Path>,
    command: DecideSalvage,
) -> Result<TaskOutcome, TaskFailure> {
    let reason = reason_text(&command.reason)?;
    if command.expected_revision < 1 || command.expected_recovery_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let task_id = uuid_of(command.task_id);
    let recovery_id = uuid_of(command.recovery_id);
    let salvage_id = uuid_of(command.salvage_id);

    let digest = decide_digest(
        task_id,
        recovery_id,
        salvage_id,
        command.expected_revision,
        command.expected_recovery_revision,
        command.decision,
        reason,
    )?;

    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let task: Option<(Uuid, Option<Uuid>, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT project_id, current_recovery_id, archived_at
         FROM aw.tasks
         WHERE workspace_id = $1 AND task_id = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((project_id, current_recovery_id, archived_at)) = task else {
        return Err(TaskFailure::NotFound);
    };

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
    if archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }

    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }

    let recovery: Option<(i64, String)> = sqlx::query_as(
        "SELECT revision, state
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
    let Some((recovery_revision, recovery_state)) = recovery else {
        return Err(TaskFailure::NotFound);
    };

    let proposal: Option<(i64, String, Uuid)> = sqlx::query_as(
        "SELECT revision, state, artifact_version_id
         FROM aw.salvage_proposals
         WHERE workspace_id = $1 AND recovery_package_id = $2 AND salvage_id = $3
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(recovery_id)
    .bind(salvage_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((salvage_revision, salvage_state, artifact_version_id)) = proposal else {
        return Err(TaskFailure::NotFound);
    };

    let conflict = if salvage_revision != command.expected_revision
        || recovery_revision != command.expected_recovery_revision
    {
        Some(TaskConflict::Revision)
    } else if salvage_state != "proposed"
        || recovery_state == "closed"
        || current_recovery_id != Some(recovery_id)
    {
        Some(TaskConflict::InvalidTransition)
    } else {
        None
    };

    if let Some(conflict) = conflict {
        let failure = TaskFailure::Conflict(conflict);
        return commit_salvage(
            tx,
            &access,
            SalvageCommit {
                workspace_id,
                project_id,
                operation_id,
                kind: OperationKind::DecideSalvage,
                fingerprint: &digest,
                salvage_id,
                salvage_revision,
                status: failure.status(),
                body: failure_body(failure),
                succeeded: false,
                action: Action::RecoveryReconcile.scope(),
                reason: Some(reason),
                facts: Vec::new(),
                at,
            },
        )
        .await;
    }

    match command.decision {
        SalvageDecisionKind::Rejected => {
            let next_revision: i64 = sqlx::query_scalar(
                "UPDATE aw.salvage_proposals
                 SET state = 'rejected',
                     revision = revision + 1,
                     decided_by_principal_id = $4,
                     decided_at = $5,
                     decision_reason = $6
                 WHERE workspace_id = $1 AND recovery_package_id = $2 AND salvage_id = $3
                 RETURNING revision",
            )
            .bind(workspace_id)
            .bind(recovery_id)
            .bind(salvage_id)
            .bind(access.principal_id)
            .bind(at)
            .bind(reason)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;

            let body = salvage_result_body(salvage_id, recovery_id, next_revision, "rejected");
            commit_salvage(
                tx,
                &access,
                SalvageCommit {
                    workspace_id,
                    project_id,
                    operation_id,
                    kind: OperationKind::DecideSalvage,
                    fingerprint: &digest,
                    salvage_id,
                    salvage_revision: next_revision,
                    status: 200,
                    body,
                    succeeded: true,
                    action: Action::RecoveryReconcile.scope(),
                    reason: Some(reason),
                    facts: vec![(
                        "recovery.changed",
                        "recovery",
                        recovery_id,
                        recovery_revision,
                        "updated",
                    )],
                    at,
                },
            )
            .await
        }
        SalvageDecisionKind::Accepted => {
            let artifact_id = verify_salvage_artifact(
                &mut tx,
                &access,
                workspace_id,
                artifact_version_id,
                artifact_root,
                at,
            )
            .await?;

            let next_revision: i64 = sqlx::query_scalar(
                "UPDATE aw.salvage_proposals
                 SET state = 'accepted',
                     revision = revision + 1,
                     decided_by_principal_id = $4,
                     decided_at = $5,
                     decision_reason = $6
                 WHERE workspace_id = $1 AND recovery_package_id = $2 AND salvage_id = $3
                 RETURNING revision",
            )
            .bind(workspace_id)
            .bind(recovery_id)
            .bind(salvage_id)
            .bind(access.principal_id)
            .bind(at)
            .bind(reason)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;

            sqlx::query(
                "INSERT INTO aw.recovery_components (
                    workspace_id, recovery_package_id, component_id, component_kind, status,
                    target_type, target_id, reason
                 ) VALUES ($1, $2, $3, 'salvage_candidate', 'verified', 'artifact', $4, $5)",
            )
            .bind(workspace_id)
            .bind(recovery_id)
            .bind(Uuid::new_v4())
            .bind(artifact_id)
            .bind(format!("accepted salvage {salvage_id}"))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;

            let next_recovery_revision: i64 = sqlx::query_scalar(
                "UPDATE aw.recovery_packages
                 SET revision = revision + 1, updated_at = $4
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

            let body = salvage_result_body(salvage_id, recovery_id, next_revision, "accepted");
            commit_salvage(
                tx,
                &access,
                SalvageCommit {
                    workspace_id,
                    project_id,
                    operation_id,
                    kind: OperationKind::DecideSalvage,
                    fingerprint: &digest,
                    salvage_id,
                    salvage_revision: next_revision,
                    status: 200,
                    body,
                    succeeded: true,
                    action: Action::RecoveryReconcile.scope(),
                    reason: Some(reason),
                    facts: vec![(
                        "recovery.changed",
                        "recovery",
                        recovery_id,
                        next_recovery_revision,
                        "updated",
                    )],
                    at,
                },
            )
            .await
        }
    }
}

async fn verify_salvage_artifact(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    artifact_version_id: Uuid,
    artifact_root: Option<&Path>,
    at: OffsetDateTime,
) -> Result<Uuid, TaskFailure> {
    type ArtifactVersionRow = (Uuid, Option<Uuid>, bool, bool, Vec<u8>, i64);
    let row: Option<ArtifactVersionRow> = sqlx::query_as(
        "SELECT v.artifact_id, a.project_id, a.archived_at IS NOT NULL,
                v.withdrawn_at IS NOT NULL, v.sha256, v.byte_count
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

    let Some((artifact_id, artifact_project_id, archived, withdrawn, sha, byte_count)) = row else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };

    if archived || withdrawn {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }

    let art_gate = disclosure::gate_scope(
        tx,
        access,
        workspace_id,
        artifact_project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?;
    if art_gate != Gate::Allowed {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }

    let blob: Option<(String, i64)> = sqlx::query_as(
        "SELECT state, byte_count
         FROM aw.artifact_blobs
         WHERE workspace_id = $1 AND sha256 = $2
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(&sha)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;

    let Some((blob_state, blob_bytes)) = blob else {
        return Err(TaskFailure::Unprocessable("integrity_mismatch"));
    };
    if blob_state != "available" || blob_bytes != byte_count {
        return Err(TaskFailure::Unprocessable("integrity_mismatch"));
    }

    let root = artifact_root.ok_or(TaskFailure::Unavailable)?;
    let expect_len =
        u64::try_from(byte_count).map_err(|_| TaskFailure::Unprocessable("integrity_mismatch"))?;
    let key = local_store::blob_key(workspace_id, &hex_encode(&sha))
        .map_err(|_| TaskFailure::Unprocessable("integrity_mismatch"))?;
    local_store::read_digest(root, &key, &sha, expect_len).map_err(|error| match error {
        StoreError::Mismatch
        | StoreError::Rejected
        | StoreError::TooLarge
        | StoreError::Failed("read-meta")
        | StoreError::Failed("open")
        | StoreError::Failed("open-meta")
        | StoreError::Failed("read") => TaskFailure::Unprocessable("integrity_mismatch"),
        _ => TaskFailure::Unavailable,
    })?;

    Ok(artifact_id)
}

async fn insert_reported_git(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
    git: &SalvageGit,
    at: OffsetDateTime,
) -> Result<Uuid, TaskFailure> {
    let repository_id = uuid_of(git.repository_id);
    let repo_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1
            FROM aw.project_repositories pr
            JOIN aw.repositories r
              ON r.workspace_id = pr.workspace_id AND r.repository_id = pr.repository_id
            WHERE pr.workspace_id = $1 AND pr.project_id = $2
              AND pr.repository_id = $3 AND r.archived_at IS NULL
         )",
    )
    .bind(workspace_id)
    .bind(project_id)
    .bind(repository_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if !repo_ok {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }

    if let Some(worktree_id) = git.worktree_id {
        let wt_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.worktrees
                WHERE workspace_id = $1 AND worktree_id = $2 AND repository_id = $3
             )",
        )
        .bind(workspace_id)
        .bind(uuid_of(worktree_id))
        .bind(repository_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !wt_ok {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
    }

    let (kind, external_reference) = if let Some(commit) = &git.commit {
        ("commit", commit.clone())
    } else if let Some(branch) = &git.branch {
        ("branch", branch.clone())
    } else if let Some(worktree_id) = git.worktree_id {
        ("diff", uuid_of(worktree_id).to_string())
    } else {
        ("diff", repository_id.to_string())
    };

    let mut evidence = json!({
        "source": "salvage_proposal",
        "repository_id": repository_id.to_string(),
    });
    if let Some(worktree_id) = git.worktree_id {
        evidence["worktree_id"] = json!(uuid_of(worktree_id).to_string());
    }
    if let Some(branch) = &git.branch {
        evidence["branch"] = json!(branch);
    }
    if let Some(commit) = &git.commit {
        evidence["commit"] = json!(commit);
    }
    if let Some(dirty_paths) = &git.dirty_paths {
        evidence["dirty_paths"] = json!(dirty_paths);
    }
    if let Some(evidence_id) = git.evidence_id {
        evidence["evidence_id"] = json!(uuid_of(evidence_id).to_string());
    }

    let git_link_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.git_links (
            workspace_id, git_link_id, project_id, repository_id, task_id,
            recorded_by_principal_id, kind, external_reference, evidence,
            verification_status, recorded_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'reported', $10)",
    )
    .bind(workspace_id)
    .bind(git_link_id)
    .bind(project_id)
    .bind(repository_id)
    .bind(task_id)
    .bind(actor_id)
    .bind(kind)
    .bind(external_reference)
    .bind(evidence)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;

    Ok(git_link_id)
}

struct SalvageCommit<'a> {
    workspace_id: Uuid,
    project_id: Uuid,
    operation_id: Uuid,
    kind: OperationKind,
    fingerprint: &'a [u8],
    salvage_id: Uuid,
    salvage_revision: i64,
    status: u16,
    body: Value,
    succeeded: bool,
    action: &'a str,
    reason: Option<&'a str>,
    facts: Vec<FactRow>,
    at: OffsetDateTime,
}

async fn commit_salvage(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    commit: SalvageCommit<'_>,
) -> Result<TaskOutcome, TaskFailure> {
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id: commit.workspace_id,
            actor_id: access.principal_id,
            operation_id: commit.operation_id,
            kind: commit.kind,
            fingerprint: commit.fingerprint,
            target_type: "salvage",
            target_id: commit.salvage_id,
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
            target_type: "salvage",
            target_id: commit.salvage_id,
            target_version: commit.salvage_revision,
            action: commit.action,
            result: if commit.succeeded {
                "succeeded"
            } else {
                "denied"
            },
            reason: commit.reason,
            at: commit.at,
            request_id: access.request_id,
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

fn salvage_result_body(salvage_id: Uuid, recovery_id: Uuid, revision: i64, status: &str) -> Value {
    json!({
        "salvage_id": salvage_id.to_string(),
        "recovery_id": recovery_id.to_string(),
        "revision": revision.to_string(),
        "status": status,
    })
}

fn validate_git(git: &SalvageGit) -> Result<(), TaskFailure> {
    if let Some(branch) = &git.branch {
        let len = branch.chars().count();
        if branch.is_empty() || len > MAX_BRANCH_CHARS || branch.contains('\0') {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    if let Some(commit) = &git.commit {
        let valid_len = commit.len() == 40 || commit.len() == 64;
        if !valid_len
            || !commit
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    if let Some(paths) = &git.dirty_paths {
        if paths.len() > MAX_DIRTY_PATHS {
            return Err(TaskFailure::InvalidRequest);
        }
        for path in paths {
            let len = path.chars().count();
            if path.is_empty() || len > MAX_DIRTY_PATH_CHARS || path.contains('\0') {
                return Err(TaskFailure::InvalidRequest);
            }
        }
    }
    Ok(())
}

fn propose_digest(
    task_id: Uuid,
    path_recovery_id: Uuid,
    body_recovery_id: Uuid,
    artifact_id: Uuid,
    artifact_version_id: Uuid,
    reason: &str,
    git: Option<&SalvageGit>,
) -> Result<[u8; 32], TaskFailure> {
    let git_json = git.map(|g| {
        json!({
            "branch": g.branch,
            "commit": g.commit,
            "dirty_paths": g.dirty_paths,
            "evidence_id": g.evidence_id.map(|id| uuid_of(id).to_string()),
            "repository_id": uuid_of(g.repository_id).to_string(),
            "worktree_id": g.worktree_id.map(|id| uuid_of(id).to_string()),
        })
    });
    fingerprint(
        OperationKind::ProposeSalvage.as_str(),
        &json!({
            "artifact_id": artifact_id.to_string(),
            "artifact_version_id": artifact_version_id.to_string(),
            "body_recovery_id": body_recovery_id.to_string(),
            "git": git_json,
            "path_recovery_id": path_recovery_id.to_string(),
            "reason": reason,
            "task_id": task_id.to_string(),
        }),
    )
}

fn decide_digest(
    task_id: Uuid,
    recovery_id: Uuid,
    salvage_id: Uuid,
    expected_revision: i64,
    expected_recovery_revision: i64,
    decision: SalvageDecisionKind,
    reason: &str,
) -> Result<[u8; 32], TaskFailure> {
    fingerprint(
        OperationKind::DecideSalvage.as_str(),
        &json!({
            "decision": decision.as_str(),
            "expected_recovery_revision": expected_recovery_revision,
            "expected_revision": expected_revision,
            "reason": reason,
            "recovery_id": recovery_id.to_string(),
            "salvage_id": salvage_id.to_string(),
            "task_id": task_id.to_string(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_git_enforces_commit_branch_and_dirty_path_bounds() {
        let ok = SalvageGit {
            repository_id: [1; 16],
            worktree_id: Some([2; 16]),
            branch: Some("feat/salvage".to_owned()),
            commit: Some("a".repeat(40)),
            dirty_paths: Some(vec!["src/lib.rs".to_owned()]),
            evidence_id: None,
        };
        assert!(validate_git(&ok).is_ok());

        let mut sha256_commit = ok.clone();
        sha256_commit.commit = Some("0123456789abcdef".repeat(4));
        assert!(validate_git(&sha256_commit).is_ok());

        let mut bad_upper = ok.clone();
        bad_upper.commit = Some("A".repeat(40));
        assert_eq!(validate_git(&bad_upper), Err(TaskFailure::InvalidRequest));

        let mut bad_len = ok.clone();
        bad_len.commit = Some("a".repeat(39));
        assert_eq!(validate_git(&bad_len), Err(TaskFailure::InvalidRequest));

        let mut bad_branch = ok.clone();
        bad_branch.branch = Some(String::new());
        assert_eq!(validate_git(&bad_branch), Err(TaskFailure::InvalidRequest));

        let mut too_many_paths = ok.clone();
        too_many_paths.dirty_paths = Some(vec!["a".to_owned(); 101]);
        assert_eq!(
            validate_git(&too_many_paths),
            Err(TaskFailure::InvalidRequest)
        );
    }

    #[test]
    fn salvage_digests_distinguish_decision_and_revisions() {
        let task_id = Uuid::from_bytes([1; 16]);
        let recovery_id = Uuid::from_bytes([2; 16]);
        let salvage_id = Uuid::from_bytes([3; 16]);

        let a = decide_digest(
            task_id,
            recovery_id,
            salvage_id,
            1,
            1,
            SalvageDecisionKind::Accepted,
            "verified",
        )
        .unwrap();
        let b = decide_digest(
            task_id,
            recovery_id,
            salvage_id,
            1,
            1,
            SalvageDecisionKind::Rejected,
            "verified",
        )
        .unwrap();
        let c = decide_digest(
            task_id,
            recovery_id,
            salvage_id,
            1,
            2,
            SalvageDecisionKind::Accepted,
            "verified",
        )
        .unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
