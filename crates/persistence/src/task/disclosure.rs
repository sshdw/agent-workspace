//! Revalidate prepared output at the point where the transport requests bytes.
//! A preparation stamp carries no authority, no plaintext proof and no open transaction.

use std::{
    sync::Arc,
    time::{Duration as MonotonicDuration, Instant},
};

use aw_application::access;
use sha2::Digest;

use super::{
    Access, Action, CredentialDigest, EventPoll, OffsetDateTime, OperationKind, PgPool, Postgres,
    PrincipalKind, Proof, ProofClass, TaskAdapter, TaskConflict, TaskFailure, Transaction, Uuid,
    Value, decision_time, encode_cursor, load_access, lock_clock, proof_digest, read_scopes,
    scan_events, unavailable, uuid_of,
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
        ProofClass::Bearer => (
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
        ),
    };

    lock_clock(tx, workspace, false).await?;
    let at = decision_time(tx).await?;
    let access = load_access(tx, class, digest, workspace, at, false).await?;
    let deadline = if let Some(deadline) = session_deadline {
        deadline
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

/// Require only the actions belonging to the projected entity kind, always
/// bounded by the actor's ceiling and its owner's direct current grants.
pub(super) async fn gate_project_actions(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    actions: &[Action],
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    if !restricted_project(tx, actor, workspace, project, actions).await? {
        return Ok(());
    }
    let subject = actor.owner_principal_id.unwrap_or(actor.principal_id);
    require_direct_project_grants(
        tx,
        ProjectAddress { workspace, project },
        &[subject],
        actions,
        at,
        deadline,
        false,
    )
    .await
}

/// Restricted collection disclosure requires the current agent grant and its
/// owner's current grant, in addition to the exact live token and owner role.
/// Do not interpret delegated or structured grants without a policy evaluator.
pub(super) async fn gate_collection_project_actions(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    actions: &[Action],
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    if !restricted_project(tx, actor, workspace, project, actions).await? {
        return Ok(());
    }
    let mut subjects = [actor.principal_id; 2];
    let count = if actor.kind == PrincipalKind::Agent {
        subjects[1] = actor.owner_principal_id.ok_or(TaskFailure::NotFound)?;
        2
    } else {
        1
    };
    require_direct_project_grants(
        tx,
        ProjectAddress { workspace, project },
        &subjects[..count],
        actions,
        at,
        deadline,
        true,
    )
    .await
}

async fn restricted_project(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    workspace: Uuid,
    project: Uuid,
    actions: &[Action],
) -> Result<bool, TaskFailure> {
    let visibility: Option<String> = sqlx::query_scalar(
        "SELECT visibility FROM aw.projects
         WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL",
    )
    .bind(workspace)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    if actions.iter().any(|action| !actor.allows(*action)) {
        return Err(TaskFailure::PermissionDenied);
    }
    match visibility.as_deref() {
        Some("workspace") => Ok(false),
        Some("restricted") => Ok(true),
        _ => Err(TaskFailure::NotFound),
    }
}

// Structured dimensions other than action names need their own evaluator.
pub(super) fn action_list_only(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == 1
            && map
                .get("scopes")
                .and_then(Value::as_array)
                .is_some_and(|list| list.iter().all(Value::is_string))
    })
}

struct ProjectAddress {
    workspace: Uuid,
    project: Uuid,
}

async fn require_direct_project_grants(
    tx: &mut Transaction<'_, Postgres>,
    address: ProjectAddress,
    subjects: &[Uuid],
    actions: &[Action],
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    strict: bool,
) -> Result<(), TaskFailure> {
    let grants: Vec<(Uuid, Value, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT principal_id, permission_scope, expires_at FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND principal_id = ANY($3)
           AND parent_grant_id IS NULL AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > $4)",
    )
    .bind(address.workspace)
    .bind(address.project)
    .bind(subjects)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for subject in subjects {
        for &action in actions {
            // Each subject needs a direct grant for each action. NULL means
            // indefinite; intersect the tightest bound for the full decision.
            let expiry = grants
                .iter()
                .filter(|(principal, scope, _)| {
                    principal == subject
                        && (!strict || action_list_only(scope))
                        && access::grant_covers(&read_scopes(scope), action)
                })
                .map(|(_, _, expires)| *expires)
                .max_by_key(|expires| (expires.is_none(), *expires))
                .ok_or(TaskFailure::NotFound)?;
            if let Some(expires) = expiry {
                *deadline = (*deadline).min(expires);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
