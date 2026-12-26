//! What the owner of a live attempt may do to its task besides working on it: record a
//! blocker, return to work, or fail the attempt.
//!
//! Every one of them is decided under the workspace clock, in this order: access to the
//! task, a receipt of the same operation, the deadline, the fence, the revision, and only
//! then the state. A caller who is no longer the owner learns nothing past `stale_fence`.
use super::*;
use aw_application::task::{BlockTask, FailTask, UnblockTask};
use aw_domain::ownership::Ownership;

const PERMISSION: Action = Action::TasksUpdate;

struct Request<'a> {
    kind: OperationKind,
    workspace: Uuid,
    operation: Uuid,
    task: Uuid,
    expected_revision: i64,
    ownership: Ownership,
    reason: Option<&'a str>,
    digest: [u8; 32],
}

/// The transaction of a request whose caller owns the attempt at the revision they named.
struct Owned {
    tx: Transaction<'static, Postgres>,
    access: Access,
    at: OffsetDateTime,
    epoch: i64,
    record: TaskRecord,
    lease: LiveLease,
}

enum Entry {
    Settled(TaskOutcome),
    Owned(Box<Owned>),
}

fn fence(ownership: &Ownership) -> Value {
    json!({
        "attempt_id": uuid_of(ownership.attempt_id).to_string(),
        "generation": ownership.generation,
        "lease_id": uuid_of(ownership.lease_id).to_string(),
    })
}

impl Request<'_> {
    async fn enter(&self, pool: &PgPool, proof: &Proof) -> Result<Entry, TaskFailure> {
        if self.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let (mut tx, access, at, epoch) = begin(pool, proof, self.workspace, true).await?;
        let record = load_task(&mut tx, self.workspace, self.task, true)
            .await?
            .ok_or(TaskFailure::NotFound)?;
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                self.workspace,
                record.project_id,
                PERMISSION,
                at,
            )
            .await?,
        )?;
        if let Some(prior) = replay(
            &mut tx,
            &access,
            self.workspace,
            self.operation,
            &self.digest,
            at,
        )
        .await?
        {
            tx.commit().await.map_err(unavailable)?;
            return Ok(Entry::Settled(prior));
        }
        let expired = expire_if_due(&mut tx, self.workspace, self.task, at).await?;
        let lease = match live_lease(&mut tx, self.workspace, self.task).await? {
            Some(lease) if self.owns(&mut tx, &access, &lease).await? => lease,
            _ => {
                return self
                    .refuse(
                        tx,
                        &access,
                        &record,
                        at,
                        TaskConflict::StaleFence,
                        expired.unwrap_or_default(),
                    )
                    .await
                    .map(Entry::Settled);
            }
        };
        if record.revision != self.expected_revision {
            return self
                .refuse(tx, &access, &record, at, TaskConflict::Revision, Vec::new())
                .await
                .map(Entry::Settled);
        }
        Ok(Entry::Owned(Box::new(Owned {
            tx,
            access,
            at,
            epoch,
            record,
            lease,
        })))
    }

    /// The exact attempt, lease, generation and credential; for an agent also the session
    /// that claimed, which has to be open still.
    async fn owns(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        access: &Access,
        lease: &LiveLease,
    ) -> Result<bool, TaskFailure> {
        if !owned_by(
            lease,
            self.ownership.attempt_id,
            self.ownership.lease_id,
            self.ownership.generation,
            access,
        ) {
            return Ok(false);
        }
        if access.kind != PrincipalKind::Agent {
            return Ok(true);
        }
        let (Some(session), Some(token)) = (lease.session_id, access.token_id) else {
            return Ok(false);
        };
        open_session(tx, self.workspace, access.principal_id, token, session).await
    }

    async fn refuse(
        &self,
        tx: Transaction<'_, Postgres>,
        access: &Access,
        record: &TaskRecord,
        at: OffsetDateTime,
        conflict: TaskConflict,
        facts: Vec<FactRow>,
    ) -> Result<TaskOutcome, TaskFailure> {
        let failure = TaskFailure::Conflict(conflict);
        commit_reasoned(
            tx,
            access,
            self.workspace,
            self.operation,
            Effect {
                kind: self.kind,
                fingerprint: &self.digest,
                target_id: self.task,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: PERMISSION.scope(),
                version: record.revision,
                session_id: None,
                facts,
            },
            self.reason,
            at,
        )
        .await
    }

    /// Refuses the owner. Nothing but the receipt may have been written before.
    async fn conflict(
        &self,
        owned: Owned,
        conflict: TaskConflict,
    ) -> Result<TaskOutcome, TaskFailure> {
        let Owned {
            tx,
            access,
            at,
            record,
            ..
        } = owned;
        self.refuse(tx, &access, &record, at, conflict, Vec::new())
            .await
    }

    /// Commits the transition that is already written and answers with the task.
    async fn succeed(&self, owned: Owned, facts: Vec<FactRow>) -> Result<TaskOutcome, TaskFailure> {
        let Owned {
            mut tx,
            access,
            at,
            lease,
            ..
        } = owned;
        let record = load_task(&mut tx, self.workspace, self.task, false)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let body = task_document(&mut tx, self.workspace, self.task, &record).await?;
        commit_reasoned(
            tx,
            &access,
            self.workspace,
            self.operation,
            Effect {
                kind: self.kind,
                fingerprint: &self.digest,
                target_id: self.task,
                project_id: record.project_id,
                status: 200,
                body,
                target_type: "task",
                succeeded: true,
                action: PERMISSION.scope(),
                version: record.revision,
                session_id: lease.session_id,
                facts,
            },
            self.reason,
            at,
        )
        .await
    }
}

/// Records the owner's blocker. The attempt stays theirs until its existing deadline, or
/// goes through the same recovery as a released lease; the blocker is then left open for
/// whoever comes next.
pub(super) async fn block_task(
    pool: &PgPool,
    command: BlockTask,
) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    let task = uuid_of(command.task_id);
    let request = Request {
        kind: OperationKind::BlockTask,
        workspace: uuid_of(command.workspace_id),
        operation: uuid_of(command.operation_id),
        task,
        expected_revision: command.expected_revision,
        ownership: command.ownership,
        reason: Some(&command.reason),
        digest: fingerprint(
            OperationKind::BlockTask.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "ownership": fence(&command.ownership),
                "reason": command.reason,
                "release_for_recovery": command.release,
                "task_id": task.to_string(),
            }),
        )?,
    };
    let mut owned = match request.enter(pool, &command.proof).await? {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Owned(owned) => *owned,
    };
    if !matches!(owned.record.state.as_str(), "claimed" | "working") {
        return request
            .conflict(owned, TaskConflict::InvalidTransition)
            .await;
    }
    sqlx::query(
        "INSERT INTO aw.task_blockers (
            workspace_id, blocker_id, task_id, opened_by_principal_id, reason, created_at
         ) VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(request.workspace)
    .bind(Uuid::new_v4())
    .bind(task)
    .bind(owned.access.principal_id)
    .bind(&command.reason)
    .bind(owned.at)
    .execute(&mut *owned.tx)
    .await
    .map_err(unavailable)?;
    let facts = if command.release {
        finish_loss(
            &mut owned.tx,
            request.workspace,
            task,
            owned.at,
            "released",
            &command.reason,
            "released",
            "lease.released",
        )
        .await?
        .ok_or(TaskFailure::Unavailable)?
    } else {
        let revision = save_revision(
            &mut owned.tx,
            request.workspace,
            task,
            owned.at,
            Some("blocked"),
            None,
        )
        .await?;
        vec![("task.changed", "task", task, revision, "updated")]
    };
    request.succeed(owned, facts).await
}

// Nothing in a blocker names its attempt. One belongs to this attempt if it was opened
// since the claim: a claim that a quota refused leaves a blocker of the same principal, but
// only while nobody holds the task. A blocker behind a resource quarantine waits for the
// disposition of that quarantine, whoever opened it.
const ATTEMPT_BLOCKERS: &str = "
SELECT b.blocker_id,
       b.opened_by_principal_id = $4 AND NOT EXISTS (
           SELECT FROM aw.resource_quarantines q
           WHERE q.workspace_id = b.workspace_id AND q.escalation_blocker_id = b.blocker_id)
FROM aw.task_blockers b
WHERE b.workspace_id = $1 AND b.task_id = $2 AND b.created_at >= $3 AND b.resolved_at IS NULL
FOR UPDATE OF b";

/// Resolves the blocker that the owner raised in this attempt and returns to work, under
/// the conditions of a start. Any other blocker raised since the claim keeps the task
/// blocked, and an older one is left as it is: it did not prevent the claim either.
pub(super) async fn unblock_task(
    pool: &PgPool,
    command: UnblockTask,
) -> Result<TaskOutcome, TaskFailure> {
    if let Some(reason) = &command.reason {
        reason_text(reason)?;
    }
    if command.context_version.len() < 16 {
        return Err(TaskFailure::InvalidRequest);
    }
    let task = uuid_of(command.task_id);
    let request = Request {
        kind: OperationKind::UnblockTask,
        workspace: uuid_of(command.workspace_id),
        operation: uuid_of(command.operation_id),
        task,
        expected_revision: command.expected_revision,
        ownership: command.ownership,
        reason: command.reason.as_deref(),
        digest: fingerprint(
            OperationKind::UnblockTask.as_str(),
            &json!({
                "context_version": command.context_version,
                "expected_revision": command.expected_revision,
                "ownership": fence(&command.ownership),
                "reason": command.reason,
                "task_id": task.to_string(),
            }),
        )?,
    };
    let mut owned = match request.enter(pool, &command.proof).await? {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Owned(owned) => *owned,
    };
    if owned.record.state != "blocked" {
        return request
            .conflict(owned, TaskConflict::InvalidTransition)
            .await;
    }
    let knowledge = crate::knowledge::knowledge_context(
        &mut owned.tx,
        &owned.access,
        request.workspace,
        task,
        owned.record.project_id,
        owned.at,
    )
    .await?;
    let current = context_version(
        task,
        owned.record.revision,
        owned.epoch,
        &knowledge.material,
    );
    if command.context_version != current {
        return request.conflict(owned, TaskConflict::ContextStale).await;
    }
    if held(&mut owned.tx, request.workspace, task).await? {
        return request.conflict(owned, TaskConflict::SchedulingHeld).await;
    }
    if unfinished_predecessors(&mut owned.tx, request.workspace, task).await? > 0 {
        return request
            .conflict(owned, TaskConflict::DependencyIncomplete)
            .await;
    }
    let blockers: Vec<(Uuid, bool)> = sqlx::query_as(ATTEMPT_BLOCKERS)
        .bind(request.workspace)
        .bind(task)
        .bind(owned.lease.issued_at)
        .bind(owned.access.principal_id)
        .fetch_all(&mut *owned.tx)
        .await
        .map_err(unavailable)?;
    if blockers.is_empty() || blockers.iter().any(|(_, own)| !own) {
        return request
            .conflict(owned, TaskConflict::InvalidTransition)
            .await;
    }
    let own: Vec<Uuid> = blockers.into_iter().map(|(id, _)| id).collect();
    sqlx::query(
        "UPDATE aw.task_blockers SET resolved_by_principal_id = $3, resolved_at = $4
         WHERE workspace_id = $1 AND blocker_id = ANY($2)",
    )
    .bind(request.workspace)
    .bind(&own)
    .bind(owned.access.principal_id)
    .bind(owned.at)
    .execute(&mut *owned.tx)
    .await
    .map_err(unavailable)?;
    let revision = save_revision(
        &mut owned.tx,
        request.workspace,
        task,
        owned.at,
        Some("working"),
        None,
    )
    .await?;
    let facts = vec![("task.changed", "task", task, revision, "updated")];
    request.succeed(owned, facts).await
}

/// Ends the attempt as unsuccessful. Its lease, locks and evidence go through the same
/// recovery package as a released lease, so a later retry finds them; only the task ends in
/// `failed`. A blocker that is still open stays open as part of that record.
pub(super) async fn fail_task(
    pool: &PgPool,
    command: FailTask,
) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    let task = uuid_of(command.task_id);
    let checkpoint = command.checkpoint_id.map(uuid_of);
    let request = Request {
        kind: OperationKind::FailTask,
        workspace: uuid_of(command.workspace_id),
        operation: uuid_of(command.operation_id),
        task,
        expected_revision: command.expected_revision,
        ownership: command.ownership,
        reason: Some(&command.reason),
        digest: fingerprint(
            OperationKind::FailTask.as_str(),
            &json!({
                "checkpoint_id": checkpoint.map(|id| id.to_string()),
                "expected_revision": command.expected_revision,
                "ownership": fence(&command.ownership),
                "reason": command.reason,
                "task_id": task.to_string(),
            }),
        )?,
    };
    let mut owned = match request.enter(pool, &command.proof).await? {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Owned(owned) => *owned,
    };
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT current_checkpoint_id FROM aw.task_attempts
         WHERE workspace_id = $1 AND attempt_id = $2",
    )
    .bind(request.workspace)
    .bind(owned.lease.attempt_id)
    .fetch_one(&mut *owned.tx)
    .await
    .map_err(unavailable)?;
    // The recovery package takes the current checkpoint of the attempt. Naming another one
    // is a conflict, whether it is superseded, foreign or unknown: the contract declares no
    // 422 for this operation.
    if !matches!(
        owned.record.state.as_str(),
        "claimed" | "working" | "blocked"
    ) || (checkpoint.is_some() && checkpoint != current)
    {
        return request
            .conflict(owned, TaskConflict::InvalidTransition)
            .await;
    }
    let closed = close_lease(
        &mut owned.tx,
        request.workspace,
        task,
        owned.at,
        "released",
        &command.reason,
        "released",
    )
    .await?
    .ok_or(TaskFailure::Unavailable)?;
    let revision = save_revision(
        &mut owned.tx,
        request.workspace,
        task,
        owned.at,
        Some("failed"),
        Some(closed.recovery_id),
    )
    .await?;
    let facts = vec![
        (
            "lease.released",
            "lease",
            closed.lease_id,
            closed.lease_revision,
            "updated",
        ),
        ("task.changed", "task", task, revision, "updated"),
        (
            "recovery.changed",
            "recovery",
            closed.recovery_id,
            1,
            "created",
        ),
    ];
    request.succeed(owned, facts).await
}
