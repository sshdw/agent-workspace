//! Revalidate prepared output at the point where the transport requests bytes.
//! A preparation stamp carries no authority, no plaintext proof and no open transaction.

use super::{
    Access, Action, CredentialDigest, EventPoll, OffsetDateTime, OperationKind, PgPool, Postgres,
    Proof, ProofClass, TaskAdapter, TaskConflict, TaskFailure, Transaction, Uuid, Value,
    apply_gate, decision_time, encode_cursor, gate_project, load_access, lock_clock, proof_digest,
    scan_events, unavailable, uuid_of,
};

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
    },
    Mutation {
        operation_id: Uuid,
        task_id: Uuid,
        kind: OperationKind,
    },
}

enum Target {
    Mcp(McpTarget),
    Events {
        task_id: Uuid,
        project_id: Uuid,
        after: i64,
        through: i64,
    },
}

#[derive(Eq, PartialEq)]
struct Stamp {
    account: Uuid,
    access: Access,
    epoch: i64,
    history: Uuid,
}

pub struct Admission {
    pool: PgPool,
    workspace: Uuid,
    digest: CredentialDigest,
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
        let batch = scan_events(&self.pool, &command).await?;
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
        let (stamp, deadline) = authority(&mut tx, workspace, proof.class, &digest).await?;
        if deadline <= decision_time(&mut tx).await? {
            return Err(TaskFailure::InvalidCredential);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Admission {
            pool: self.pool.clone(),
            workspace,
            digest,
            stamp,
        })
    }
}

impl Admission {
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
) -> Result<(Stamp, OffsetDateTime), TaskFailure> {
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
    Ok((
        Stamp {
            account,
            access,
            epoch,
            history,
        },
        deadline,
    ))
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
        let mut tx = pool.begin().await.map_err(unavailable)?;
        let (current, mut deadline) =
            authority(&mut tx, *workspace, stamp.access.class, digest).await?;
        if current != *stamp {
            return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
        }
        self.recheck_target(&mut tx, &mut deadline).await?;
        // The last statement uses database time after every potentially blocking lock.
        if deadline <= decision_time(&mut tx).await? {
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
        deadline: &mut OffsetDateTime,
    ) -> Result<(), TaskFailure> {
        let workspace = self.admission.workspace;
        let access = &self.admission.stamp.access;
        let (task_id, project, action) = match self.target {
            Target::Mcp(McpTarget::Workspace) => return Ok(()),
            Target::Mcp(McpTarget::Task {
                task_id,
                project_id,
            }) => (task_id, project_id, Action::TasksRead),
            Target::Mcp(McpTarget::Receipt {
                operation_id,
                task_id,
                project_id,
            }) => {
                if !access.allows(Action::OperationsRead) {
                    return Err(TaskFailure::PermissionDenied);
                }
                let expires: OffsetDateTime = sqlx::query_scalar(
                    "SELECT result_expires_at FROM aw.operations
                     WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3
                       AND target_type = 'task' AND target_id = $4
                       AND response_body IS NOT NULL AND compacted_at IS NULL",
                )
                .bind(workspace)
                .bind(access.principal_id)
                .bind(operation_id)
                .bind(task_id)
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
                let action = match kind {
                    OperationKind::ClaimTask => Action::TasksClaim,
                    OperationKind::StartTask => Action::TasksUpdate,
                    OperationKind::PublishResult => Action::TasksResult,
                    _ => return Err(TaskFailure::PermissionDenied),
                };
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
        sqlx::query(
            "SELECT 1 FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2 AND project_id = $3",
        )
        .bind(workspace)
        .bind(task_id)
        .bind(project)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::NotFound)?;
        let at = decision_time(tx).await?;
        apply_gate(gate_project(tx, access, workspace, project, Action::TasksRead, at).await?)?;
        if action != Action::TasksRead {
            apply_gate(gate_project(tx, access, workspace, project, action, at).await?)?;
        }
        // Recheck the time boundary even if a grant expires during the final ACL reads
        // without a revoke or epoch bump. Never infer unimplemented delegated authority.
        let (expiry, delegated): (Option<OffsetDateTime>, bool) = sqlx::query_as(
            "SELECT min(expires_at), count(parent_grant_id) > 0 FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = $2 AND principal_id IN ($3, $4)
               AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > $5)",
        )
        .bind(workspace)
        .bind(project)
        .bind(access.principal_id)
        .bind(access.owner_principal_id)
        .bind(at)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if delegated {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(expiry) = expiry {
            *deadline = (*deadline).min(expiry);
        }
        Ok(())
    }
}
