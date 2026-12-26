//! What a person decides about a task whoever works on it: cancel, reopen, archive.
//!
//! Each is settled under the workspace clock, in this order: access to the task, a receipt
//! of the same operation, archival, the revision, and only then the state.
use super::*;
use aw_application::task::TaskDecision;

const DEPENDENT_BATCH: i64 = 100;

struct Request<'a> {
    kind: OperationKind,
    action: Action,
    workspace: Uuid,
    operation: Uuid,
    task: Uuid,
    expected_revision: i64,
    reason: &'a str,
    digest: [u8; 32],
}

/// The transaction of a request that is allowed in the current state of its task.
struct Open {
    tx: Transaction<'static, Postgres>,
    access: Access,
    at: OffsetDateTime,
}

enum Entry {
    Settled(TaskOutcome),
    Open(Box<Open>),
}

impl<'a> Request<'a> {
    fn new(
        kind: OperationKind,
        action: Action,
        command: &'a TaskDecision,
    ) -> Result<Self, TaskFailure> {
        let reason = reason_text(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let task = uuid_of(command.task_id);
        Ok(Self {
            kind,
            action,
            workspace: uuid_of(command.workspace_id),
            operation: uuid_of(command.operation_id),
            task,
            expected_revision: command.expected_revision,
            reason,
            digest: fingerprint(
                kind.as_str(),
                &json!({
                    "expected_revision": command.expected_revision,
                    "reason": reason,
                    "task_id": task.to_string(),
                }),
            )?,
        })
    }

    async fn enter(
        &self,
        pool: &PgPool,
        proof: &Proof,
        eligible: fn(&str) -> bool,
    ) -> Result<Entry, TaskFailure> {
        let (mut tx, access, at, _) = begin(pool, proof, self.workspace, true).await?;
        let record = load_task(&mut tx, self.workspace, self.task, true)
            .await?
            .ok_or(TaskFailure::NotFound)?;
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                self.workspace,
                record.project_id,
                self.action,
                at,
            )
            .await?,
        )?;
        // `tasks.approve` delegates to an agent only a routine review or evidence, which
        // a reopening is not.
        if self.action == Action::TasksApprove && access.kind != PrincipalKind::Human {
            return Err(TaskFailure::PermissionDenied);
        }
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
        if record.archived_at.is_some() {
            return Err(TaskFailure::NotFound);
        }
        let conflict = if record.revision != self.expected_revision {
            TaskConflict::Revision
        } else if !eligible(&record.state) {
            TaskConflict::InvalidTransition
        } else {
            return Ok(Entry::Open(Box::new(Open { tx, access, at })));
        };
        let failure = TaskFailure::Conflict(conflict);
        self.commit(
            tx,
            &access,
            at,
            &record,
            failure.status(),
            failure_body(failure),
            Vec::new(),
        )
        .await
        .map(Entry::Settled)
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit(
        &self,
        tx: Transaction<'_, Postgres>,
        access: &Access,
        at: OffsetDateTime,
        record: &TaskRecord,
        status: u16,
        body: Value,
        facts: Vec<FactRow>,
    ) -> Result<TaskOutcome, TaskFailure> {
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
                status,
                body,
                target_type: "task",
                succeeded: status == 200,
                action: self.action.scope(),
                version: record.revision,
                session_id: None,
                facts,
            },
            Some(self.reason),
            at,
        )
        .await
    }

    /// Commits the transition that is already written and answers with the task.
    async fn succeed(&self, open: Open, facts: Vec<FactRow>) -> Result<TaskOutcome, TaskFailure> {
        let Open { mut tx, access, at } = open;
        let record = load_task(&mut tx, self.workspace, self.task, false)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let body = task_document(&mut tx, self.workspace, self.task, &record).await?;
        self.commit(tx, &access, at, &record, 200, body, facts)
            .await
    }
}

/// Closes what recovery still had to do for a task whose work is retired. The packages keep
/// their evidence, and external operations are not touched.
async fn retire_recovery(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    task: Uuid,
    at: OffsetDateTime,
) -> Result<Vec<FactRow>, TaskFailure> {
    let closed: Vec<(Uuid, i64, Uuid)> = sqlx::query_as(
        "UPDATE aw.recovery_packages
         SET state = 'closed', revision = revision + 1, updated_at = $3
         WHERE workspace_id = $1 AND task_id = $2 AND state IN ('preparing', 'ready', 'blocked')
         RETURNING recovery_package_id, revision, attempt_id",
    )
    .bind(workspace)
    .bind(task)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let attempts: Vec<String> = closed.iter().map(|row| row.2.to_string()).collect();
    sqlx::query(
        "UPDATE aw.jobs
         SET state = 'cancelled', finished_at = $3, claim_id = NULL, claim_expires_at = NULL
         WHERE workspace_id = $1 AND job_kind = 'task_recovery' AND dedup_key = ANY($2)
           AND state IN ('ready', 'running')",
    )
    .bind(workspace)
    .bind(&attempts)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(closed
        .into_iter()
        .map(|(id, revision, _)| ("recovery.changed", "recovery", id, revision, "updated"))
        .collect())
}

/// Ends the work on a task. A live attempt loses its lease and locks, quarantined ones
/// excepted, and leaves its evidence in a package that is closed at once. A hold stays: it
/// has a command of its own and still applies if the task is reopened.
pub(super) async fn cancel_task(
    pool: &PgPool,
    command: TaskDecision,
) -> Result<TaskOutcome, TaskFailure> {
    let request = Request::new(OperationKind::CancelTask, Action::TasksCancel, &command)?;
    let mut open = match request
        .enter(pool, &command.proof, |state| !terminal_state(state))
        .await?
    {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Open(open) => *open,
    };
    let (workspace, task, at) = (request.workspace, request.task, open.at);
    let mut recovery = None;
    // An attempt past its deadline has expired, whatever is decided about the task now.
    let mut facts = match expire_if_due(&mut open.tx, workspace, task, at).await? {
        Some(facts) => facts,
        None => match close_lease(
            &mut open.tx,
            workspace,
            task,
            at,
            "revoked",
            "cancelled",
            "revoked",
        )
        .await?
        {
            Some(closed) => {
                recovery = Some(closed.recovery_id);
                vec![
                    (
                        "lease.revoked",
                        "lease",
                        closed.lease_id,
                        closed.lease_revision,
                        "updated",
                    ),
                    (
                        "recovery.changed",
                        "recovery",
                        closed.recovery_id,
                        1,
                        "created",
                    ),
                ]
            }
            None => Vec::new(),
        },
    };
    let reviews: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE aw.reviews SET state = 'cancelled', resolved_at = $3
         WHERE workspace_id = $1 AND task_id = $2 AND state = 'requested'
         RETURNING review_id",
    )
    .bind(workspace)
    .bind(task)
    .bind(at)
    .fetch_all(&mut *open.tx)
    .await
    .map_err(unavailable)?;
    facts.extend(
        reviews
            .into_iter()
            .map(|id| ("review.changed", "review", id, 1, "updated")),
    );
    facts.extend(retire_recovery(&mut open.tx, workspace, task, at).await?);
    let revision = save_revision(
        &mut open.tx,
        workspace,
        task,
        at,
        Some("cancelled"),
        recovery,
    )
    .await?;
    facts.push(("task.changed", "task", task, revision, "updated"));
    request.succeed(open, facts).await
}

/// Returns a finished or cancelled task to the queue. Its attempts, results and verdicts
/// stay stored, but the next execution needs a claim, a result and a review of its own.
pub(super) async fn reopen_task(
    pool: &PgPool,
    command: TaskDecision,
) -> Result<TaskOutcome, TaskFailure> {
    let request = Request::new(OperationKind::ReopenTask, Action::TasksApprove, &command)?;
    let mut open = match request
        .enter(pool, &command.proof, |state| {
            matches!(state, "done" | "cancelled")
        })
        .await?
    {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Open(open) => *open,
    };
    let next = if unfinished_predecessors(&mut open.tx, request.workspace, request.task).await? > 0
    {
        "waiting_dependency"
    } else {
        "todo"
    };
    // Without a current result, neither the old one nor an approval of it can complete the
    // task again.
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks
         SET state = $4, current_result_id = NULL, updated_at = $3, revision = revision + 1
         WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
    )
    .bind(request.workspace)
    .bind(request.task)
    .bind(open.at)
    .bind(next)
    .fetch_one(&mut *open.tx)
    .await
    .map_err(unavailable)?;
    let mut facts = vec![("task.changed", "task", request.task, revision, "updated")];
    suspend_dependents(&request, &mut open, &mut facts).await?;
    request.succeed(open, facts).await
}

/// Takes readiness from the tasks that need this one to be `done`. The walk ends at the
/// direct dependents: none of them enters or leaves `done` here, so nothing changes for the
/// tasks behind them. A dependent in review or in recovery has no attempt to end, and one
/// that is finished keeps its history.
async fn suspend_dependents(
    request: &Request<'_>,
    open: &mut Open,
    facts: &mut Vec<FactRow>,
) -> Result<(), TaskFailure> {
    let (workspace, at) = (request.workspace, open.at);
    let mut after = None;
    loop {
        let batch: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT t.task_id, t.project_id, t.state
             FROM aw.task_dependencies d
             JOIN aw.tasks t ON t.workspace_id = d.workspace_id AND t.task_id = d.task_id
             WHERE d.workspace_id = $1 AND d.predecessor_task_id = $2
               AND t.state IN ('todo', 'claimed', 'working', 'blocked')
               AND ($3::uuid IS NULL OR t.task_id > $3)
             ORDER BY t.task_id LIMIT $4
             FOR UPDATE OF t",
        )
        .bind(workspace)
        .bind(request.task)
        .bind(after)
        .bind(DEPENDENT_BATCH)
        .fetch_all(&mut *open.tx)
        .await
        .map_err(unavailable)?;
        let Some((last, _, _)) = batch.last() else {
            return Ok(());
        };
        after = Some(*last);
        for (task, project, state) in batch {
            let changed = if state == "todo" {
                let waiting = Some("waiting_dependency");
                let revision =
                    save_revision(&mut open.tx, workspace, task, at, waiting, None).await?;
                vec![("task.changed", "task", task, revision, "updated")]
            } else if let Some(lost) = expire_if_due(&mut open.tx, workspace, task, at).await? {
                lost
            } else {
                finish_loss(
                    &mut open.tx,
                    workspace,
                    task,
                    at,
                    "revoked",
                    "dependency_invalid",
                    "revoked",
                    "lease.revoked",
                )
                .await?
                .ok_or(TaskFailure::Unavailable)?
            };
            let revision = changed
                .iter()
                .find(|fact| fact.1 == "task")
                .map(|fact| fact.3)
                .ok_or(TaskFailure::Unavailable)?;
            outbox::insert_audit(
                &mut open.tx,
                Audit {
                    workspace_id: workspace,
                    project_id: Some(project),
                    actor_id: open.access.principal_id,
                    session_id: None,
                    operation_id: Some(request.operation),
                    target_type: "task",
                    target_id: task,
                    target_version: revision,
                    action: request.action.scope(),
                    result: "succeeded",
                    reason: Some("predecessor_reopened"),
                    at,
                },
            )
            .await
            .map_err(unavailable)?;
            facts.extend(changed);
        }
    }
}

/// Puts a terminal task away. It keeps its state, so the tasks that depend on it are as
/// ready as before.
pub(super) async fn archive_task(
    pool: &PgPool,
    command: TaskDecision,
) -> Result<TaskOutcome, TaskFailure> {
    let request = Request::new(OperationKind::ArchiveTask, Action::TasksArchive, &command)?;
    let mut open = match request.enter(pool, &command.proof, terminal_state).await? {
        Entry::Settled(outcome) => return Ok(outcome),
        Entry::Open(open) => *open,
    };
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks SET archived_at = $3, updated_at = $3, revision = revision + 1
         WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
    )
    .bind(request.workspace)
    .bind(request.task)
    .bind(open.at)
    .fetch_one(&mut *open.tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE aw.workspace_objects SET archived_at = $3
         WHERE workspace_id = $1 AND object_id = $2 AND object_type = 'task'",
    )
    .bind(request.workspace)
    .bind(request.task)
    .bind(open.at)
    .execute(&mut *open.tx)
    .await
    .map_err(unavailable)?;
    // Nothing leads out of the archive, so a failed task is not retried from it either.
    let mut facts = retire_recovery(&mut open.tx, request.workspace, request.task, open.at).await?;
    facts.push(("task.changed", "task", request.task, revision, "updated"));
    request.succeed(open, facts).await
}
