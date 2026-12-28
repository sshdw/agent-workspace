//! Revalidate prepared output at the point where the transport requests bytes.
//! A preparation stamp carries no authority, no plaintext proof and no open transaction.

use std::{
    sync::Arc,
    time::{Duration as MonotonicDuration, Instant},
};

use aw_application::access;
use sha2::Digest;

use super::{
    Access, Action, CredentialDigest, EventPoll, Gate, OffsetDateTime, OperationKind, PgPool,
    Postgres, PrincipalKind, Proof, ProofClass, TaskAdapter, TaskConflict, TaskFailure,
    Transaction, Uuid, Value, decision_time, encode_cursor, load_access, lock_clock, proof_digest,
    read_scopes, scan_events, unavailable, uuid_of,
};

// Start the monotonic allowance before BEGIN; install the longer server-side
// bound before touching authority rows. The server also terminates the
// transaction when a suspended response body is never polled again.
const ACCEPT_TIMEOUT: MonotonicDuration = MonotonicDuration::from_secs(3);
const FENCE_TIMEOUT_SQL: &str = "SET LOCAL transaction_timeout = '4s'";

/// Only the projections supported by the gated HTTP fixture.
#[derive(Clone, Copy)]
pub enum McpTarget {
    Workspace,
    Task {
        task_id: Uuid,
        project_id: Uuid,
    },
    Receipt {
        operation_id: Uuid,
        task_id: Uuid,
        project_id: Uuid,
        kind: OperationKind,
    },
    Mutation {
        operation_id: Uuid,
        task_id: Uuid,
        kind: OperationKind,
    },
    Error(BoundMcpError),
}

/// A checked disposition before MCP serializes either output. Handoff must
/// still reauthorize it; a prepared live result is never converted there.
pub enum McpReceiptLookup {
    Live(McpTarget),
    Expired(McpTarget),
}

/// Inputs identify operations to look up; they are never proof of a target.
#[derive(Clone, Copy)]
pub enum McpErrorScope {
    ReceiptMismatch {
        operation_id: Uuid,
        task_id: Uuid,
        kind: OperationKind,
    },
    ReceiptExpired {
        operation_id: Uuid,
        mutation: Option<(Uuid, OperationKind)>,
    },
    StoredRejection {
        operation_id: Uuid,
        task_id: Uuid,
        kind: OperationKind,
        rejection: TaskConflict,
    },
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct TaskScope {
    task_id: Uuid,
    project_id: Uuid,
    action: Action,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ReceiptScope {
    task: TaskScope,
    operation_kind: OperationKind,
}

struct StoredTaskReceipt {
    task_id: Uuid,
    project_id: Uuid,
    operation_kind: OperationKind,
    expires: OffsetDateTime,
    compacted: bool,
    rejection_code: Option<String>,
}

impl StoredTaskReceipt {
    fn expired(&self, at: OffsetDateTime) -> bool {
        self.compacted || self.expires <= at
    }

    fn scope(&self, action: Action) -> ReceiptScope {
        ReceiptScope {
            task: TaskScope {
                task_id: self.task_id,
                project_id: self.project_id,
                action,
            },
            operation_kind: self.operation_kind,
        }
    }
}

#[derive(Clone, Copy)]
pub struct BoundMcpError {
    request: McpErrorScope,
    requested: Option<TaskScope>,
    receipt: ReceiptScope,
}

enum Target {
    Page {
        query: Box<super::pages::Page>,
        projection: [u8; 32],
    },
    Mcp(McpTarget),
    Events {
        task_id: Uuid,
        project_id: Uuid,
        after: i64,
        through: i64,
    },
    Activity {
        query: Box<super::activity::ActivityQuery>,
        projection: [u8; 32],
    },
}

#[derive(Clone, Eq, PartialEq)]
struct Stamp {
    account: Uuid,
    access: Access,
    epoch: i64,
    history: Uuid,
}

struct Authority {
    stamp: Stamp,
    at: OffsetDateTime,
    deadline: OffsetDateTime,
}

#[derive(Clone)]
pub struct Admission {
    pool: PgPool,
    workspace: Uuid,
    digest: Arc<CredentialDigest>,
    stamp: Stamp,
}

pub struct Disclosure {
    admission: Admission,
    target: Target,
}

/// Each pair is the cursor immediately after one projected event and the event.
pub struct PreparedEvents {
    pub disclosure: Disclosure,
    pub events: Vec<(String, Value)>,
}

impl TaskAdapter {
    /// REST collections use the same admission and transport fence as
    /// other finite disclosures. Retain only the query, digest and stamp.
    pub(super) async fn prepare_task_page(
        &self,
        command: aw_application::task::ListTaskPage,
    ) -> Result<(String, Disclosure), TaskFailure> {
        let workspace = uuid_of(command.workspace_id);
        let digest = proof_digest(&command.proof)?;
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let Authority {
            stamp,
            at,
            mut deadline,
        } = authority(&mut tx, workspace, command.proof.class, &digest).await?;
        let query = super::pages::Page::new(
            command,
            &stamp.access,
            stamp.epoch,
            stamp.history,
            &digest,
            at,
        )?;
        let body = query
            .project(&mut tx, &stamp.access, at, &mut deadline)
            .await?;
        if deadline <= decision_time(&mut tx).await? {
            return Err(TaskFailure::InvalidCredential);
        }
        tx.commit().await.map_err(unavailable)?;
        let target = Target::Page {
            query: Box::new(query),
            projection: super::Sha256::digest(body.as_bytes()).into(),
        };
        let admission = Admission {
            pool: self.pool.clone(),
            workspace,
            digest: Arc::new(digest),
            stamp,
        };
        Ok((body, Disclosure { admission, target }))
    }

    /// Timeline, audit, and audit export share one fence. Export writes its audit row
    /// before the page is committed. A failed write returns no rows.
    pub async fn read_activity(
        &self,
        command: aw_application::audit::ActivityRead,
    ) -> Result<(String, Disclosure), TaskFailure> {
        let workspace = uuid_of(command.workspace_id);
        let digest = proof_digest(&command.proof)?;
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let Authority {
            stamp,
            at,
            deadline,
        } = authority(&mut tx, workspace, command.proof.class, &digest).await?;
        let export = command.kind == aw_application::audit::ActivityKind::Export;
        let mut query = super::activity::ActivityQuery::open(
            &mut tx,
            &command,
            &stamp.access,
            stamp.epoch,
            stamp.history,
            &digest,
            at,
        )
        .await?;
        if export {
            let request_id = command.proof.request_id.ok_or(TaskFailure::Unavailable)?;
            query
                .write_export(&mut tx, Uuid::from_bytes(request_id), at)
                .await?;
        }
        let body = query.project(&mut tx, at).await?;
        if deadline <= decision_time(&mut tx).await? {
            return Err(TaskFailure::InvalidCredential);
        }
        tx.commit().await.map_err(unavailable)?;
        let target = Target::Activity {
            query: Box::new(query),
            projection: super::Sha256::digest(body.as_bytes()).into(),
        };
        let admission = Admission {
            pool: self.pool.clone(),
            workspace,
            digest: Arc::new(digest),
            stamp,
        };
        Ok((body, Disclosure { admission, target }))
    }

    /// Capture identity and visibility *before* negotiation, SDK dispatch or serialization.
    pub async fn admit_mcp(
        &self,
        workspace: Uuid,
        proof: &Proof,
    ) -> Result<Admission, TaskFailure> {
        if proof.class != ProofClass::Bearer {
            return Err(TaskFailure::InvalidCredential);
        }
        let admission = self.capture(workspace, proof).await?;
        if !admission.stamp.access.allows(Action::WorkspaceRead) {
            return Err(TaskFailure::PermissionDenied);
        }
        Ok(admission)
    }

    /// Unmounted, bounded task projection. Uses the existing poll cursor solely for the
    /// fixture. It does not supply the confidential cursor required for a live SSE route.
    pub async fn prepare_event_frames(
        &self,
        command: EventPoll,
    ) -> Result<PreparedEvents, TaskFailure> {
        let workspace = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let admission = self.capture(workspace, &command.proof).await?;
        let batch = scan_events(&self.pool, &command, false).await?;
        let mut events = Vec::with_capacity(batch.events.len());
        for (position, mut event) in batch.events {
            // The task event scope alone does not establish separate actor or receipt access.
            let fields = event.as_object_mut().ok_or(TaskFailure::Unavailable)?;
            fields.remove("actor");
            fields.remove("operation_id");
            fields.remove("correlation_id");
            let cursor = encode_cursor(
                &command.cursor_key,
                workspace,
                admission.stamp.access.principal_id,
                admission.stamp.epoch,
                position,
                task_id,
            )?;
            events.push((cursor, event));
        }
        Ok(PreparedEvents {
            disclosure: Disclosure {
                admission,
                target: Target::Events {
                    task_id,
                    project_id: batch.project_id,
                    after: batch.after,
                    through: batch.through,
                },
            },
            events,
        })
    }

    async fn capture(&self, workspace: Uuid, proof: &Proof) -> Result<Admission, TaskFailure> {
        let digest = proof_digest(proof)?;
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let Authority {
            stamp, deadline, ..
        } = authority(&mut tx, workspace, proof.class, &digest).await?;
        if deadline <= decision_time(&mut tx).await? {
            return Err(TaskFailure::InvalidCredential);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Admission {
            pool: self.pool.clone(),
            workspace,
            digest: Arc::new(digest),
            stamp,
        })
    }
}

impl Admission {
    /// Resolve and authorize an error's provenance independently of its text.
    /// An unresolved resource is concealed by the adapter, not downgraded to
    /// an unscoped copy of the original code.
    pub async fn bind_mcp_error(&self, request: McpErrorScope) -> Result<McpTarget, TaskFailure> {
        let (mut tx, mut deadline) = self.begin_mcp_binding().await?;
        let binding = self.resolve_error(&mut tx, request, &mut deadline).await?;
        if deadline <= decision_time(&mut tx).await? {
            return Err(TaskFailure::InvalidCredential);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(McpTarget::Error(binding))
    }

    /// Resolve the receipt behind an apparent success before projecting it.
    /// The shared REST handler may still have the body of an overdue receipt.
    pub async fn bind_mcp_lookup(
        &self,
        operation_id: Uuid,
        task_id: Uuid,
        project_id: Uuid,
        operation_kind: &str,
    ) -> Result<McpReceiptLookup, TaskFailure> {
        let (mut tx, mut deadline) = self.begin_mcp_binding().await?;
        let access = &self.stamp.access;
        if !access.allows(Action::OperationsRead) {
            return Err(TaskFailure::PermissionDenied);
        }
        let stored = self.stored_task_receipt(&mut tx, operation_id).await?;
        if stored.task_id != task_id
            || stored.project_id != project_id
            || stored.operation_kind.as_str() != operation_kind
        {
            return Err(TaskFailure::NotFound);
        }
        let receipt = stored.scope(Action::TasksRead);
        let at = decision_time(&mut tx).await?;
        gate_task(
            &mut tx,
            access,
            self.workspace,
            receipt.task,
            at,
            &mut deadline,
        )
        .await?;

        let observed = decision_time(&mut tx).await?;
        if deadline <= observed {
            return Err(TaskFailure::InvalidCredential);
        }
        let output = if stored.expired(observed) {
            McpReceiptLookup::Expired(McpTarget::Error(BoundMcpError {
                request: McpErrorScope::ReceiptExpired {
                    operation_id,
                    mutation: None,
                },
                requested: None,
                receipt,
            }))
        } else {
            McpReceiptLookup::Live(McpTarget::Receipt {
                operation_id,
                task_id,
                project_id,
                kind: stored.operation_kind,
            })
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(output)
    }

    async fn begin_mcp_binding(
        &self,
    ) -> Result<(Transaction<'_, Postgres>, OffsetDateTime), TaskFailure> {
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let Authority {
            stamp: current,
            deadline,
            ..
        } = authority(
            &mut tx,
            self.workspace,
            self.stamp.access.class,
            &self.digest,
        )
        .await?;
        if current != self.stamp {
            return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
        }
        Ok((tx, deadline))
    }

    async fn resolve_error(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        request: McpErrorScope,
        deadline: &mut OffsetDateTime,
    ) -> Result<BoundMcpError, TaskFailure> {
        let workspace = self.workspace;
        let access = &self.stamp.access;
        let at = decision_time(tx).await?;
        let (operation_id, mutation) = match request {
            McpErrorScope::ReceiptMismatch {
                operation_id,
                task_id,
                kind,
            }
            | McpErrorScope::StoredRejection {
                operation_id,
                task_id,
                kind,
                ..
            } => (operation_id, Some((task_id, kind))),
            McpErrorScope::ReceiptExpired {
                operation_id,
                mutation,
            } => (operation_id, mutation),
        };
        let requested = if let Some((task_id, kind)) = mutation {
            let target = resolve_task_scope(tx, workspace, task_id, mutation_action(kind)?).await?;
            gate_task(tx, access, workspace, target, at, deadline).await?;
            Some(target)
        } else {
            if !access.allows(Action::OperationsRead) {
                return Err(TaskFailure::PermissionDenied);
            }
            None
        };

        let stored = self.stored_task_receipt(tx, operation_id).await?;
        match request {
            McpErrorScope::StoredRejection { rejection, .. } => {
                // First delivery and replay both disclose stored outcome
                // state, not merely a visible task. Re-prove the exact key,
                // kind, target and rejection, and bound acceptance by expiry.
                if mutation != Some((stored.task_id, stored.operation_kind))
                    || stored.expired(at)
                    || stored.rejection_code.as_deref() != Some(rejection.code())
                {
                    return Err(TaskFailure::NotFound);
                }
                *deadline = (*deadline).min(stored.expires);
            }
            McpErrorScope::ReceiptExpired { .. } if !stored.expired(at) => {
                return Err(TaskFailure::NotFound);
            }
            // Mismatch reveals a currently authorized retained descriptor,
            // not outcome bytes. Compaction must not erase that distinction.
            _ => {}
        }
        let action = if mutation.is_some() {
            mutation_action(stored.operation_kind)?
        } else {
            Action::TasksRead
        };
        let receipt = stored.scope(action);
        gate_task(tx, access, workspace, receipt.task, at, deadline).await?;
        Ok(BoundMcpError {
            request,
            requested,
            receipt,
        })
    }

    async fn stored_task_receipt(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        operation_id: Uuid,
    ) -> Result<StoredTaskReceipt, TaskFailure> {
        let (task_id, project_id, kind, expires, compacted, rejection_code): (
            Uuid,
            Uuid,
            String,
            OffsetDateTime,
            bool,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT o.target_id, t.project_id, o.operation_kind, o.result_expires_at,
                    (o.compacted_at IS NOT NULL OR o.response_body IS NULL),
                    CASE WHEN o.outcome = 'rejected' AND o.response_status >= 400
                         THEN o.response_body #>> '{error,code}' END
             FROM aw.operations o JOIN aw.tasks t
               ON t.workspace_id = o.workspace_id AND t.task_id = o.target_id
             WHERE o.workspace_id = $1 AND o.actor_principal_id = $2
               AND o.operation_id = $3 AND o.target_type = 'task'",
        )
        .bind(self.workspace)
        .bind(self.stamp.access.principal_id)
        .bind(operation_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::NotFound)?;
        // Only fixture operation families have an approved projection here.
        let operation_kind = [
            OperationKind::ClaimTask,
            OperationKind::StartTask,
            OperationKind::PublishResult,
        ]
        .into_iter()
        .find(|candidate| candidate.as_str() == kind)
        .ok_or(TaskFailure::NotFound)?;
        Ok(StoredTaskReceipt {
            task_id,
            project_id,
            operation_kind,
            expires,
            compacted,
            rejection_code,
        })
    }

    pub fn for_mcp(self, target: McpTarget) -> Disclosure {
        Disclosure {
            admission: self,
            target: Target::Mcp(target),
        }
    }
}

/// Lock the global human account (also for an agent's owner), then any browser
/// session, then the same clock and credential rows used by the revocation paths.
/// Resolve the exact proof again *after* waiting. Passive delivery never touches idle time.
async fn authority(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    class: ProofClass,
    digest: &CredentialDigest,
) -> Result<Authority, TaskFailure> {
    let hash = digest.as_storage_bytes().as_slice();
    let (account, session_deadline) = match class {
        ProofClass::WebSession => {
            let (user, deadline) = super::lock_browser_authority(tx, digest, false).await?;
            (user, Some(deadline))
        }
        ProofClass::Bearer => {
            let kind: Option<String> = sqlx::query_scalar(
                "SELECT p.kind FROM aw.api_tokens t
                 JOIN aw.principals p USING (workspace_id, principal_id)
                 WHERE t.secret_hash = $1 AND t.workspace_id = $2",
            )
            .bind(hash)
            .bind(workspace)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            if kind.as_deref() == Some("service") {
                // A service principal has no human account. Lock the live principal instead.
                (
                    sqlx::query_scalar(
                        "SELECT p.principal_id FROM aw.api_tokens t
                         JOIN aw.principals p USING (workspace_id, principal_id)
                         WHERE t.secret_hash = $1 AND t.workspace_id = $2
                           AND p.kind = 'service' AND p.disabled_at IS NULL
                           AND t.revoked_at IS NULL
                         FOR SHARE OF p",
                    )
                    .bind(hash)
                    .bind(workspace)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(unavailable)?
                    .ok_or(TaskFailure::InvalidCredential)?,
                    None,
                )
            } else {
                (
                    sqlx::query_scalar(
                        "SELECT u.user_id FROM aw.api_tokens t
                     JOIN aw.principals p USING (workspace_id, principal_id)
                     JOIN aw.principals h ON h.workspace_id = p.workspace_id
                        AND h.principal_id = COALESCE(p.owner_principal_id, p.principal_id)
                     JOIN aw.human_users u ON u.user_id = h.user_id
                     WHERE t.secret_hash = $1 AND t.workspace_id = $2 AND u.disabled_at IS NULL
                     FOR SHARE OF u",
                    )
                    .bind(hash)
                    .bind(workspace)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(unavailable)?
                    .ok_or(TaskFailure::InvalidCredential)?,
                    None,
                )
            }
        }
    };

    lock_clock(tx, workspace, false).await?;
    let at = decision_time(tx).await?;
    let access = load_access(tx, class, digest, workspace, at, false).await?;
    let deadline = if let Some(deadline) = session_deadline {
        deadline
    } else if access.kind == PrincipalKind::Service {
        sqlx::query_scalar(
            "SELECT t.expires_at FROM aw.api_tokens t
             JOIN aw.principals p USING (workspace_id, principal_id)
             WHERE t.workspace_id = $1 AND t.api_token_id = $2
               AND p.principal_id = $3 AND p.kind = 'service' AND p.disabled_at IS NULL
               AND t.revoked_at IS NULL",
        )
        .bind(workspace)
        .bind(access.token_id)
        .bind(account)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::InvalidCredential)?
    } else {
        // The task baseline has no persisted child delegation template. Never infer
        // an inherited grant from lineage or a still-active child token alone.
        sqlx::query_scalar(
            "SELECT LEAST(t.expires_at, a.lifetime_ends_at)
             FROM aw.api_tokens t
             JOIN aw.principals p USING (workspace_id, principal_id)
             JOIN aw.principals h ON h.workspace_id = p.workspace_id
                AND h.principal_id = COALESCE(p.owner_principal_id, p.principal_id)
             LEFT JOIN aw.agents a ON a.workspace_id = p.workspace_id AND a.agent_id = p.principal_id
             WHERE t.workspace_id = $1 AND t.api_token_id = $2
               AND h.user_id = $3 AND h.disabled_at IS NULL
               AND (p.kind = 'human' OR (p.kind = 'agent' AND a.lifecycle = 'active'
                    AND a.parent_agent_id IS NULL))",
        )
        .bind(workspace)
        .bind(access.token_id)
        .bind(account)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::InvalidCredential)?
    };
    let (epoch, history) = sqlx::query_as(
        "SELECT authz_epoch, history_epoch FROM aw.workspace_clocks WHERE workspace_id = $1",
    )
    .bind(workspace)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(Authority {
        stamp: Stamp {
            account,
            access,
            epoch,
            history,
        },
        at,
        deadline,
    })
}

impl Disclosure {
    /// Invoke the synchronous, nonblocking transport decision once under the read fence.
    /// Neither a transaction nor a reusable authorization permit escapes to the caller.
    /// A refused handoff must come back through this method on the next demand.
    pub async fn handoff<T>(&self, accept: impl FnOnce() -> T) -> Result<T, TaskFailure> {
        let Admission {
            pool,
            workspace,
            digest,
            stamp,
        } = &self.admission;
        let started = Instant::now();
        let mut tx = pool.begin().await.map_err(unavailable)?;
        sqlx::query(FENCE_TIMEOUT_SQL)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let Authority {
            stamp: current,
            at,
            mut deadline,
        } = authority(&mut tx, *workspace, stamp.access.class, digest).await?;
        if current != *stamp {
            return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
        }
        self.recheck_target(&mut tx, at, &mut deadline).await?;
        // Only the database establishes authority time. Charge all time since
        // sending that final query against the remaining validity, including
        // delays before the next body poll. The earlier local cutoff is also
        // inside the independently enforced transaction lifetime.
        let sample_started = Instant::now();
        let remaining = MonotonicDuration::try_from(deadline - decision_time(&mut tx).await?)
            .map_err(|_| TaskFailure::InvalidCredential)?;
        let observed = Instant::now();
        if !within_deadline(started, sample_started, observed, remaining) {
            return Err(TaskFailure::InvalidCredential);
        }
        let accepted = accept();
        // No writes. SQLx schedules rollback on drop. No commit, socket wait or
        // asynchronous cleanup between the transport decision and returning to the poller.
        drop(tx);
        Ok(accepted)
    }

    async fn recheck_target(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        at: OffsetDateTime,
        deadline: &mut OffsetDateTime,
    ) -> Result<(), TaskFailure> {
        let workspace = self.admission.workspace;
        let access = &self.admission.stamp.access;
        let (task_id, project, action) = match self.target {
            Target::Page {
                ref query,
                projection,
            } => {
                // Recompute the authorized page (including links and the seek
                // boundary) under this poll's fence, not just its project IDs.
                let current = query.project(tx, access, at, deadline).await?;
                if !super::same_bytes(&projection, &super::Sha256::digest(current.as_bytes())) {
                    return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
                }
                return Ok(());
            }
            Target::Activity {
                ref query,
                projection,
            } => {
                let current = query.project(tx, at).await?;
                if !super::same_bytes(&projection, &super::Sha256::digest(current.as_bytes())) {
                    return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
                }
                return Ok(());
            }
            Target::Mcp(McpTarget::Workspace) => return Ok(()),
            Target::Mcp(McpTarget::Error(prepared)) => {
                let current = self
                    .admission
                    .resolve_error(tx, prepared.request, deadline)
                    .await?;
                if current.requested != prepared.requested || current.receipt != prepared.receipt {
                    return Err(TaskFailure::NotFound);
                }
                return Ok(());
            }
            Target::Mcp(McpTarget::Task {
                task_id,
                project_id,
            }) => (task_id, project_id, Action::TasksRead),
            Target::Mcp(McpTarget::Receipt {
                operation_id,
                task_id,
                project_id,
                kind,
            }) => {
                if !access.allows(Action::OperationsRead) {
                    return Err(TaskFailure::PermissionDenied);
                }
                let expires: OffsetDateTime = sqlx::query_scalar(
                    "SELECT result_expires_at FROM aw.operations
                     WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3
                       AND target_type = 'task' AND target_id = $4 AND operation_kind = $5
                       AND response_body IS NOT NULL AND compacted_at IS NULL",
                )
                .bind(workspace)
                .bind(access.principal_id)
                .bind(operation_id)
                .bind(task_id)
                .bind(kind.as_str())
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?
                .ok_or(TaskFailure::NotFound)?;
                *deadline = (*deadline).min(expires);
                (task_id, project_id, Action::TasksRead)
            }
            Target::Mcp(McpTarget::Mutation {
                operation_id,
                task_id,
                kind,
            }) => {
                let action = mutation_action(kind)?;
                // Bind even a replay to the actor's committed operation and original project.
                let (project_id, expires): (Uuid, OffsetDateTime) = sqlx::query_as(
                    "SELECT a.project_id, o.result_expires_at
                     FROM aw.operations o JOIN aw.audit_records a
                       USING (workspace_id, actor_principal_id, operation_id, target_type, target_id)
                     WHERE o.workspace_id = $1 AND o.actor_principal_id = $2 AND o.operation_id = $3
                       AND o.target_type = 'task' AND o.target_id = $4 AND o.operation_kind = $5
                       AND o.response_body IS NOT NULL AND o.compacted_at IS NULL
                       AND o.outcome = 'succeeded' AND a.action = $6 AND a.result = 'succeeded'",
                )
                .bind(workspace).bind(access.principal_id).bind(operation_id).bind(task_id)
                .bind(kind.as_str()).bind(action.scope())
                .fetch_optional(&mut **tx).await.map_err(unavailable)?
                .ok_or(TaskFailure::NotFound)?;
                *deadline = (*deadline).min(expires);
                (task_id, project_id, action)
            }
            Target::Events {
                task_id,
                project_id,
                after,
                through,
            } => {
                let (high, retained) = super::clock_marks(tx, workspace).await?;
                if after < retained || through > high {
                    return Err(TaskFailure::Gone("cursor_expired"));
                }
                (task_id, project_id, Action::EventsRead)
            }
        };
        let expected = TaskScope {
            task_id,
            project_id: project,
            action,
        };
        let resolved = resolve_task_scope(tx, workspace, task_id, action).await?;
        if resolved != expected {
            return Err(TaskFailure::NotFound);
        }
        let at = decision_time(tx).await?;
        gate_task(tx, access, workspace, resolved, at, deadline).await
    }
}

fn within_deadline(
    started: Instant,
    sample_started: Instant,
    observed: Instant,
    remaining: MonotonicDuration,
) -> bool {
    observed.duration_since(started) < ACCEPT_TIMEOUT
        && observed.duration_since(sample_started) < remaining
}

fn mutation_action(kind: OperationKind) -> Result<Action, TaskFailure> {
    Ok(match kind {
        OperationKind::ClaimTask => Action::TasksClaim,
        OperationKind::StartTask => Action::TasksUpdate,
        OperationKind::PublishResult => Action::TasksResult,
        _ => return Err(TaskFailure::PermissionDenied),
    })
}

async fn resolve_task_scope(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    task_id: Uuid,
    action: Action,
) -> Result<TaskScope, TaskFailure> {
    let project_id = sqlx::query_scalar(
        "SELECT project_id FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(workspace)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(TaskScope {
        task_id,
        project_id,
        action,
    })
}

/// Intersect action-specific actor authority (including its bearer ceiling)
/// with the owner's current project access. A direct agent grant cannot keep
/// a restricted project visible after the owner's project authorization ends.
async fn gate_task(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    target: TaskScope,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    gate_project(
        tx,
        actor,
        workspace,
        target.project_id,
        target.action,
        at,
        deadline,
    )
    .await
}

/// Canonical project visibility state for server-side ACL evaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectVisibility {
    Missing,
    Workspace,
    Restricted,
}

/// Active or candidate project grant record evaluated by the canonical
/// project-visibility policy.
#[derive(Clone, Debug)]
pub(crate) struct ProjectGrantRecord {
    pub(crate) principal_id: Uuid,
    pub(crate) permission_scope: Value,
    pub(crate) parent_grant_id: Option<Uuid>,
    pub(crate) revoked: bool,
    pub(crate) expires_at: Option<OffsetDateTime>,
}

/// Canonical visibility gate plus any tightened grant expiry bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VisibilityDecision {
    pub(crate) gate: Gate,
    pub(crate) deadline: Option<OffsetDateTime>,
}

/// Canonical workspace-level (`project_id = None`) visibility decision.
/// Returns `Allowed` only when the actor's ceiling permits every required action;
/// otherwise returns `Hidden` so workspace-level object lookups do not leak existence.
pub(crate) fn evaluate_workspace_visibility(actor: &Access, actions: &[Action]) -> Gate {
    if !actions.is_empty() && actions.iter().all(|action| actor.allows(*action)) {
        Gate::Allowed
    } else {
        Gate::Hidden
    }
}

fn required_subjects(actor: &Access) -> Option<([Uuid; 2], usize)> {
    match actor.kind {
        PrincipalKind::Human => Some(([actor.principal_id, actor.principal_id], 1)),
        PrincipalKind::Agent => {
            let owner = actor.owner_principal_id?;
            Some(([actor.principal_id, owner], 2))
        }
        PrincipalKind::Service => None,
    }
}

/// Canonical project-visibility evaluator shared by Knowledge, Artifact, Search,
/// Collections, Task, Git, Review, and transport-fenced disclosure paths.
///
/// Rules:
/// - Missing/archived/unknown projects are always `Gate::Hidden`.
/// - Workspace-visible projects allow when `actor.allows(action)` holds for every
///   required action, and return `Gate::Denied` otherwise.
/// - Restricted projects require direct (`parent_grant_id IS NULL`), active
///   (unrevoked, unexpired), strict `action_list_only` grants covering every
///   required action for:
///   - `actor.principal_id` when `actor.kind == PrincipalKind::Human`
///   - BOTH `actor.principal_id` AND `actor.owner_principal_id` when
///     `actor.kind == PrincipalKind::Agent`.
///
///   Missing required grants always conceal as `Gate::Hidden`. When grants cover
///   all required actions, `actor.allows(action)` is still enforced (`Gate::Denied`
///   if the actor ceiling forbids any action), and the tightest grant expiry across
///   all required `(subject, action)` pairs is returned as `deadline`.
pub(crate) fn evaluate_project_visibility(
    visibility: ProjectVisibility,
    actor: &Access,
    actions: &[Action],
    grants: &[ProjectGrantRecord],
    at: OffsetDateTime,
) -> VisibilityDecision {
    if actions.is_empty() {
        return VisibilityDecision {
            gate: Gate::Hidden,
            deadline: None,
        };
    }
    let ceiling_allows = actions.iter().all(|action| actor.allows(*action));
    match visibility {
        ProjectVisibility::Missing => VisibilityDecision {
            gate: Gate::Hidden,
            deadline: None,
        },
        ProjectVisibility::Workspace => VisibilityDecision {
            gate: if ceiling_allows {
                Gate::Allowed
            } else {
                Gate::Denied
            },
            deadline: None,
        },
        ProjectVisibility::Restricted => {
            let Some((subjects, count)) = required_subjects(actor) else {
                return VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                };
            };
            let mut tightened: Option<OffsetDateTime> = None;
            for subject in &subjects[..count] {
                for &action in actions {
                    // Each required subject needs a direct, active, strict grant
                    // covering each required action. `None` expiry means indefinite;
                    // pick the longest-lived matching grant for this `(subject, action)`
                    // and intersect the tightest bound across the full decision.
                    let Some(expiry) = grants
                        .iter()
                        .filter(|grant| {
                            grant.principal_id == *subject
                                && grant.parent_grant_id.is_none()
                                && !grant.revoked
                                && grant.expires_at.is_none_or(|expires| expires > at)
                                && action_list_only(&grant.permission_scope)
                                && access::grant_covers(
                                    &read_scopes(&grant.permission_scope),
                                    action,
                                )
                        })
                        .map(|grant| grant.expires_at)
                        .max_by_key(|expires| (expires.is_none(), *expires))
                    else {
                        return VisibilityDecision {
                            gate: Gate::Hidden,
                            deadline: None,
                        };
                    };
                    if let Some(expires) = expiry {
                        tightened = Some(match tightened {
                            Some(current) => current.min(expires),
                            None => expires,
                        });
                    }
                }
            }
            if ceiling_allows {
                VisibilityDecision {
                    gate: Gate::Allowed,
                    deadline: tightened,
                }
            } else {
                VisibilityDecision {
                    gate: Gate::Denied,
                    deadline: None,
                }
            }
        }
    }
}

/// Canonical evaluator for optional project scope (`None` = workspace-level).
#[cfg(test)]
pub(crate) fn evaluate_scope_visibility(
    project: Option<ProjectVisibility>,
    actor: &Access,
    actions: &[Action],
    grants: &[ProjectGrantRecord],
    at: OffsetDateTime,
) -> VisibilityDecision {
    match project {
        Some(visibility) => evaluate_project_visibility(visibility, actor, actions, grants, at),
        None => VisibilityDecision {
            gate: evaluate_workspace_visibility(actor, actions),
            deadline: None,
        },
    }
}

pub(super) async fn gate_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    action: Action,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    gate_project_actions(
        tx,
        actor,
        workspace,
        project,
        &[Action::TasksRead, action],
        at,
        deadline,
    )
    .await
}

/// Evaluate canonical project visibility and return both `Gate` and any grant
/// expiry deadline bound.
pub(crate) async fn gate_project_visibility(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    actions: &[Action],
    at: OffsetDateTime,
) -> Result<VisibilityDecision, TaskFailure> {
    let visibility: Option<String> = sqlx::query_scalar(
        "SELECT visibility FROM aw.projects
         WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL",
    )
    .bind(workspace)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;

    let visibility = match visibility.as_deref() {
        Some("workspace") => ProjectVisibility::Workspace,
        Some("restricted") => ProjectVisibility::Restricted,
        _ => ProjectVisibility::Missing,
    };

    if visibility != ProjectVisibility::Restricted {
        return Ok(evaluate_project_visibility(
            visibility,
            actor,
            actions,
            &[],
            at,
        ));
    }

    let Some((subjects, count)) = required_subjects(actor) else {
        return Ok(VisibilityDecision {
            gate: Gate::Hidden,
            deadline: None,
        });
    };

    let rows: Vec<(Uuid, Value, Option<Uuid>, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT principal_id, permission_scope, parent_grant_id, expires_at
         FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND principal_id = ANY($3)
           AND parent_grant_id IS NULL AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > $4)",
    )
    .bind(workspace)
    .bind(project)
    .bind(&subjects[..count])
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;

    let grants: Vec<ProjectGrantRecord> = rows
        .into_iter()
        .map(
            |(principal_id, permission_scope, parent_grant_id, expires_at)| ProjectGrantRecord {
                principal_id,
                permission_scope,
                parent_grant_id,
                revoked: false,
                expires_at,
            },
        )
        .collect();

    Ok(evaluate_project_visibility(
        visibility, actor, actions, &grants, at,
    ))
}

/// Canonical project-or-workspace-level visibility gate for Knowledge, Artifact,
/// and mutation replay paths.
pub(crate) async fn gate_scope(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Option<Uuid>,
    action: Action,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    match project {
        Some(project_id) => {
            Ok(
                gate_project_visibility(tx, actor, workspace, project_id, &[action], at)
                    .await?
                    .gate,
            )
        }
        None => Ok(evaluate_workspace_visibility(actor, &[action])),
    }
}

/// Canonical project action gate with deadline propagation for Search,
/// Collections, MCP, and Event disclosure paths.
pub(crate) async fn gate_project_actions(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    actions: &[Action],
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    let decision = gate_project_visibility(tx, actor, workspace, project, actions, at).await?;
    super::apply_gate(decision.gate)?;
    if let Some(expires) = decision.deadline {
        *deadline = (*deadline).min(expires);
    }
    Ok(())
}

// Structured dimensions other than action names need their own evaluator.
pub(crate) fn action_list_only(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == 1
            && map
                .get("scopes")
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().all(Value::is_string))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw_domain::workspace::Role;
    use serde_json::json;
    use time::Duration;

    fn human(id: Uuid, role: Role) -> Access {
        Access {
            principal_id: id,
            kind: PrincipalKind::Human,
            class: ProofClass::WebSession,
            role: Some(role),
            owner_role: Some(role),
            owner_principal_id: None,
            scopes: Vec::new(),
            token_id: None,
            user_id: Some(Uuid::from_u128(10)),
            web_session_id: Some(Uuid::from_u128(11)),
            request_id: None,
        }
    }

    fn agent(id: Uuid, owner: Uuid, owner_role: Role, scopes: &[&str]) -> Access {
        Access {
            principal_id: id,
            kind: PrincipalKind::Agent,
            class: ProofClass::Bearer,
            role: None,
            owner_role: Some(owner_role),
            owner_principal_id: Some(owner),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            token_id: Some(Uuid::from_u128(12)),
            user_id: None,
            web_session_id: None,
            request_id: None,
        }
    }

    fn direct_grant(
        principal_id: Uuid,
        scopes: &[&str],
        expires_at: Option<OffsetDateTime>,
    ) -> ProjectGrantRecord {
        ProjectGrantRecord {
            principal_id,
            permission_scope: json!({ "scopes": scopes }),
            parent_grant_id: None,
            revoked: false,
            expires_at,
        }
    }

    #[test]
    fn final_clock_sample_and_transaction_have_conservative_deadlines() {
        let started = Instant::now();
        let queried = started + MonotonicDuration::from_millis(100);
        let remaining = MonotonicDuration::from_millis(150);
        assert!(within_deadline(
            started,
            queried,
            queried + MonotonicDuration::from_millis(149),
            remaining
        ));
        assert!(!within_deadline(
            started,
            queried,
            queried + remaining,
            remaining
        ));
        assert!(!within_deadline(
            started,
            queried,
            started + ACCEPT_TIMEOUT,
            MonotonicDuration::from_secs(60)
        ));
    }

    #[test]
    fn restricted_project_agent_grant_matrix_requires_both_owner_and_agent() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(30);
        let owner_id = Uuid::from_u128(1);
        let agent_id = Uuid::from_u128(2);
        let actor = agent(
            agent_id,
            owner_id,
            Role::Member,
            &[
                "tasks.read",
                "knowledge.read",
                "artifacts.read",
                "projects.read",
            ],
        );
        let owner_exp = now + Duration::minutes(10);
        let agent_exp = now + Duration::minutes(5);
        let owner_grant = direct_grant(owner_id, &["projects.read"], Some(owner_exp));
        let agent_grant = direct_grant(
            agent_id,
            &[
                "tasks.read",
                "knowledge.read",
                "artifacts.read",
                "projects.read",
            ],
            Some(agent_exp),
        );

        for action in [
            Action::KnowledgeRead,
            Action::ArtifactsRead,
            Action::TasksRead,
            Action::ProjectsRead,
        ] {
            // (a) owner-only grant -> hidden
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &actor,
                    &[action],
                    std::slice::from_ref(&owner_grant),
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                },
                "owner-only grant must not reveal restricted project for {action:?}"
            );

            // (b) agent-only grant -> hidden
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &actor,
                    &[action],
                    std::slice::from_ref(&agent_grant),
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                },
                "agent-only grant must not reveal restricted project for {action:?}"
            );

            // (c) both owner + agent grants -> allowed with tightest deadline
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &actor,
                    &[action],
                    &[owner_grant.clone(), agent_grant.clone()],
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Allowed,
                    deadline: Some(agent_exp),
                },
                "both active direct grants must allow {action:?} with tightest deadline"
            );

            // (d) neither grant -> hidden
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &actor,
                    &[action],
                    &[],
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                },
                "neither grant must conceal restricted project for {action:?}"
            );
        }
    }

    #[test]
    fn restricted_project_rejects_revoked_expired_delegated_and_structured_grants() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(30);
        let owner_id = Uuid::from_u128(1);
        let agent_id = Uuid::from_u128(2);
        let actor = agent(agent_id, owner_id, Role::Member, &["knowledge.read"]);
        let owner_valid = direct_grant(owner_id, &["projects.read"], None);

        let invalid_agent_grants = [
            ProjectGrantRecord {
                revoked: true,
                ..direct_grant(agent_id, &["knowledge.read"], None)
            },
            direct_grant(agent_id, &["knowledge.read"], Some(now)),
            direct_grant(
                agent_id,
                &["knowledge.read"],
                Some(now - Duration::seconds(1)),
            ),
            ProjectGrantRecord {
                parent_grant_id: Some(Uuid::from_u128(99)),
                ..direct_grant(agent_id, &["knowledge.read"], None)
            },
            ProjectGrantRecord {
                principal_id: agent_id,
                permission_scope: json!({ "scopes": ["knowledge.read"], "task_ids": [] }),
                parent_grant_id: None,
                revoked: false,
                expires_at: None,
            },
            ProjectGrantRecord {
                principal_id: agent_id,
                permission_scope: json!({ "scopes": ["knowledge.read", null] }),
                parent_grant_id: None,
                revoked: false,
                expires_at: None,
            },
        ];

        for invalid in invalid_agent_grants {
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &actor,
                    &[Action::KnowledgeRead],
                    &[owner_valid.clone(), invalid],
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                }
            );
        }

        // Cross-kind isolation: tasks.read does not cover knowledge.read or artifacts.read.
        let tasks_only = direct_grant(agent_id, &["tasks.read"], None);
        for action in [Action::KnowledgeRead, Action::ArtifactsRead] {
            assert_eq!(
                evaluate_project_visibility(
                    ProjectVisibility::Restricted,
                    &agent(
                        agent_id,
                        owner_id,
                        Role::Member,
                        &["tasks.read", "knowledge.read", "artifacts.read"]
                    ),
                    &[action],
                    &[owner_valid.clone(), tasks_only.clone()],
                    now,
                ),
                VisibilityDecision {
                    gate: Gate::Hidden,
                    deadline: None,
                }
            );
        }
    }

    #[test]
    fn workspace_visible_and_workspace_level_and_ceiling_semantics_are_consistent() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(30);
        let owner_id = Uuid::from_u128(1);
        let agent_id = Uuid::from_u128(2);
        let reader_agent = agent(
            agent_id,
            owner_id,
            Role::Member,
            &["knowledge.read", "artifacts.read"],
        );
        let viewer = human(owner_id, Role::Viewer);

        // Workspace-visible project allowed with no project grants when ceiling permits.
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Workspace,
                &reader_agent,
                &[Action::KnowledgeRead],
                &[],
                now,
            ),
            VisibilityDecision {
                gate: Gate::Allowed,
                deadline: None,
            }
        );

        // Workspace-visible project denied when actor ceiling lacks action.
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Workspace,
                &reader_agent,
                &[Action::KnowledgePublish],
                &[],
                now,
            ),
            VisibilityDecision {
                gate: Gate::Denied,
                deadline: None,
            }
        );
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Workspace,
                &viewer,
                &[Action::KnowledgePublish],
                &[],
                now,
            ),
            VisibilityDecision {
                gate: Gate::Denied,
                deadline: None,
            }
        );

        // Restricted project with both grants still enforces actor ceiling (Denied).
        let grants = [
            direct_grant(owner_id, &["projects.manage"], None),
            direct_grant(agent_id, &["knowledge.publish"], None),
        ];
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Restricted,
                &reader_agent,
                &[Action::KnowledgePublish],
                &grants,
                now,
            ),
            VisibilityDecision {
                gate: Gate::Denied,
                deadline: None,
            }
        );

        // Workspace-level (project_id = None): allowed iff actor ceiling permits, else hidden.
        assert_eq!(
            evaluate_scope_visibility(None, &reader_agent, &[Action::KnowledgeRead], &[], now,),
            VisibilityDecision {
                gate: Gate::Allowed,
                deadline: None,
            }
        );
        assert_eq!(
            evaluate_scope_visibility(None, &reader_agent, &[Action::KnowledgePublish], &[], now,),
            VisibilityDecision {
                gate: Gate::Hidden,
                deadline: None,
            }
        );

        // Missing/archived project is always hidden.
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Missing,
                &reader_agent,
                &[Action::KnowledgeRead],
                &grants,
                now,
            ),
            VisibilityDecision {
                gate: Gate::Hidden,
                deadline: None,
            }
        );
    }

    #[test]
    fn deadline_propagation_picks_longest_per_subject_and_tightest_across_requirements() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(30);
        let owner_id = Uuid::from_u128(1);
        let agent_id = Uuid::from_u128(2);
        let actor = agent(
            agent_id,
            owner_id,
            Role::Member,
            &["tasks.read", "knowledge.read"],
        );
        let t1 = now + Duration::minutes(5);
        let t2 = now + Duration::minutes(15);
        let t3 = now + Duration::minutes(20);

        // Owner has short grant + indefinite grant -> indefinite wins for owner.
        // Agent has t1 and t2 for tasks.read (t2 wins), and only t1 for knowledge.read (t1 wins).
        // Combined across [TasksRead, KnowledgeRead] -> tightest is min(t2, t1) = t1.
        let grants = [
            direct_grant(owner_id, &["projects.read"], Some(t1)),
            direct_grant(owner_id, &["projects.read"], None),
            direct_grant(agent_id, &["tasks.read"], Some(t1)),
            direct_grant(agent_id, &["tasks.read"], Some(t2)),
            direct_grant(agent_id, &["knowledge.read"], Some(t1)),
            direct_grant(owner_id, &["knowledge.read"], Some(t3)),
        ];
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Restricted,
                &actor,
                &[Action::TasksRead, Action::KnowledgeRead],
                &grants,
                now,
            ),
            VisibilityDecision {
                gate: Gate::Allowed,
                deadline: Some(t1),
            }
        );
        // For TasksRead alone, agent's t2 wins over t1, and owner's indefinite wins -> Some(t2).
        assert_eq!(
            evaluate_project_visibility(
                ProjectVisibility::Restricted,
                &actor,
                &[Action::TasksRead],
                &grants,
                now,
            ),
            VisibilityDecision {
                gate: Gate::Allowed,
                deadline: Some(t2),
            }
        );
    }
}
