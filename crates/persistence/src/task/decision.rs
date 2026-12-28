//! What a person decides about a task whoever works on it: cancel, reopen, archive.
//!
//! Each is settled under the workspace clock, in this order: access to the task, a receipt
//! of the same operation, archival, the revision, and only then the state.
use super::*;
use aw_application::task::{RetryTask, TaskDecision, UpdateTask};
use aw_domain::ownership::Ownership;
use std::collections::HashSet;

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
                    request_id: open.access.request_id,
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

fn unique_strings(items: &[String]) -> bool {
    let mut seen = HashSet::with_capacity(items.len());
    items.iter().all(|item| seen.insert(item.as_str()))
}

fn fence_json(ownership: &Ownership) -> Value {
    json!({
        "attempt_id": uuid_of(ownership.attempt_id).to_string(),
        "generation": ownership.generation,
        "lease_id": uuid_of(ownership.lease_id).to_string(),
    })
}

fn validate_update(command: &UpdateTask) -> Result<[u8; 32], TaskFailure> {
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    if let Some(title) = &command.title {
        task::title(title).map_err(|_| TaskFailure::InvalidRequest)?;
    }
    if let Some(description) = &command.description {
        task::body_text(description).map_err(|_| TaskFailure::InvalidRequest)?;
    }
    if let Some(priority) = command.priority {
        task::priority(i64::from(priority)).map_err(|_| TaskFailure::InvalidRequest)?;
    }
    if let Some(items) = &command.acceptance_criteria {
        if items.len() > task::CRITERIA_MAX {
            return Err(TaskFailure::InvalidRequest);
        }
        for item in items {
            task::body_text(item).map_err(|_| TaskFailure::InvalidRequest)?;
        }
    }
    if let Some(capabilities) = &command.required_capabilities {
        if capabilities.len() > 100 || !unique_strings(capabilities) {
            return Err(TaskFailure::InvalidRequest);
        }
        for capability in capabilities {
            task::capability_id(capability).map_err(|_| TaskFailure::InvalidRequest)?;
        }
    }
    if let Some(policy) = &command.review_policy {
        validate_policy(policy)?;
        if !unique_strings(&policy.allowed_reviewer_kinds)
            || !unique_strings(&policy.required_check_ids)
        {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    let task_id = uuid_of(command.task_id);
    let mut canonical = json!({
        "acceptance_criteria": command.acceptance_criteria,
        "description": command.description,
        "expected_revision": command.expected_revision,
        "priority": command.priority,
        "required_capabilities": command.required_capabilities,
        "task_id": task_id.to_string(),
        "title": command.title,
        "unsupported": command.unsupported,
    });
    if let Some(parent) = command.parent_task_id {
        canonical["parent_task_id"] = json!(parent.map(|id| uuid_of(id).to_string()));
    }
    if let Some(policy) = &command.review_policy {
        canonical["review_policy"] = policy_json(Some(policy));
    }
    if let Some(ownership) = &command.ownership {
        canonical["ownership"] = fence_json(ownership);
    }
    fingerprint(OperationKind::UpdateTask.as_str(), &canonical)
}

/// Edits versioned task metadata and policy within project scope.
pub(super) async fn update_task(
    pool: &PgPool,
    command: UpdateTask,
) -> Result<TaskOutcome, TaskFailure> {
    let digest = validate_update(&command)?;
    let workspace_id = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let task_id = uuid_of(command.task_id);
    let parent = command.parent_task_id.map(|target| target.map(uuid_of));

    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let record = load_task(&mut tx, workspace_id, task_id, true)
        .await?
        .ok_or(TaskFailure::NotFound)?;
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksUpdate,
            at,
        )
        .await?,
    )?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    if record.archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }
    let reject = |tx, failure: TaskFailure, facts: Vec<FactRow>| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::UpdateTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: Action::TasksUpdate.scope(),
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if command.unsupported
        || command
            .required_capabilities
            .as_ref()
            .is_some_and(|items| !items.is_empty())
    {
        return reject(
            tx,
            TaskFailure::Unprocessable("capability_unavailable"),
            Vec::new(),
        )
        .await;
    }
    let mut session_id = None;
    if let Some(fence) = command.ownership {
        if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
            return reject(tx, TaskFailure::Conflict(TaskConflict::StaleFence), facts).await;
        }
        let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
            return reject(
                tx,
                TaskFailure::Conflict(TaskConflict::StaleFence),
                Vec::new(),
            )
            .await;
        };
        if !binding_matches(&access, &lease)
            || lease.attempt_id != uuid_of(fence.attempt_id)
            || lease.lease_id != uuid_of(fence.lease_id)
            || lease.generation != fence.generation
        {
            return reject(
                tx,
                TaskFailure::Conflict(TaskConflict::StaleFence),
                Vec::new(),
            )
            .await;
        }
        if access.kind == PrincipalKind::Agent {
            let (Some(session), Some(token)) = (lease.session_id, access.token_id) else {
                return reject(
                    tx,
                    TaskFailure::Conflict(TaskConflict::StaleFence),
                    Vec::new(),
                )
                .await;
            };
            if !open_session(&mut tx, workspace_id, access.principal_id, token, session).await? {
                return reject(
                    tx,
                    TaskFailure::Conflict(TaskConflict::StaleFence),
                    Vec::new(),
                )
                .await;
            }
        }
        session_id = lease.session_id;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(TaskConflict::Revision),
            Vec::new(),
        )
        .await;
    }
    if let Some(Some(parent_id)) = parent {
        if parent_id == task_id {
            return reject(
                tx,
                TaskFailure::Conflict(TaskConflict::DependencyCycle),
                Vec::new(),
            )
            .await;
        }
        let valid_parent: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM aw.tasks
                WHERE workspace_id = $1 AND project_id = $2 AND task_id = $3
                  AND archived_at IS NULL
             )",
        )
        .bind(workspace_id)
        .bind(record.project_id)
        .bind(parent_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !valid_parent {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let cycle: bool = sqlx::query_scalar(
            "WITH RECURSIVE up (task_id) AS (
                SELECT $2::uuid
                UNION
                SELECT t.parent_task_id
                FROM up
                JOIN aw.tasks t ON t.workspace_id = $1 AND t.task_id = up.task_id
                WHERE t.parent_task_id IS NOT NULL AND up.task_id <> $3
             )
             SELECT EXISTS (SELECT FROM up WHERE task_id = $3)",
        )
        .bind(workspace_id)
        .bind(parent_id)
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if cycle {
            return reject(
                tx,
                TaskFailure::Conflict(TaskConflict::DependencyCycle),
                Vec::new(),
            )
            .await;
        }
    }
    let acceptance = command
        .acceptance_criteria
        .as_ref()
        .map(|items| json!({ "items": items }));
    let capabilities = command
        .required_capabilities
        .as_ref()
        .map(|items| json!({ "items": items }));
    let policy = command
        .review_policy
        .as_ref()
        .map(|policy| policy_json(Some(policy)));
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks
         SET title = COALESCE($4, title),
             description = COALESCE($5, description),
             priority = COALESCE($6, priority),
             acceptance_criteria = COALESCE($7, acceptance_criteria),
             required_capabilities = COALESCE($8, required_capabilities),
             review_policy = COALESCE($9, review_policy),
             parent_task_id = CASE WHEN $10 THEN $11 ELSE parent_task_id END,
             updated_at = $3,
             revision = revision + 1
         WHERE workspace_id = $1 AND task_id = $2
         RETURNING revision",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .bind(command.title.as_deref())
    .bind(command.description.as_deref())
    .bind(command.priority)
    .bind(acceptance)
    .bind(capabilities)
    .bind(policy)
    .bind(parent.is_some())
    .bind(parent.flatten())
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let updated = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &updated).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::UpdateTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: updated.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: Action::TasksUpdate.scope(),
            version: revision,
            session_id,
            facts: vec![("task.changed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

fn validate_retry(command: &RetryTask) -> Result<(&str, [u8; 32]), TaskFailure> {
    let reason = reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let task_id = uuid_of(command.task_id);
    let mut canonical = json!({
        "expected_revision": command.expected_revision,
        "reason": reason,
        "task_id": task_id.to_string(),
    });
    if let Some(recovery_id) = command.recovery_id {
        canonical["recovery_id"] = json!(uuid_of(recovery_id).to_string());
    }
    let digest = fingerprint(OperationKind::RetryTask.as_str(), &canonical)?;
    Ok((reason, digest))
}

/// Requeues a failed task, or a lost task whose recovery package is ready.
pub(super) async fn retry_task(
    pool: &PgPool,
    command: RetryTask,
) -> Result<TaskOutcome, TaskFailure> {
    let (reason, digest) = validate_retry(&command)?;
    let workspace_id = uuid_of(command.workspace_id);
    let operation_id = uuid_of(command.operation_id);
    let task_id = uuid_of(command.task_id);
    let recovery_id = command.recovery_id.map(uuid_of);

    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let record = load_task(&mut tx, workspace_id, task_id, true)
        .await?
        .ok_or(TaskFailure::NotFound)?;
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksAssign,
            at,
        )
        .await?,
    )?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    if record.archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }
    let reject = |tx, failure: TaskFailure| {
        commit_reasoned(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::RetryTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: Action::TasksAssign.scope(),
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            Some(reason),
            at,
        )
    };
    if record.revision != command.expected_revision {
        return reject(tx, TaskFailure::Conflict(TaskConflict::Revision)).await;
    }
    if !matches!(record.state.as_str(), "failed" | "worker_lost") {
        return reject(tx, TaskFailure::Conflict(TaskConflict::InvalidTransition)).await;
    }
    if let Some(named) = recovery_id {
        let pkg_state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM aw.recovery_packages
             WHERE workspace_id = $1 AND task_id = $2 AND recovery_package_id = $3
             FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(named)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(pkg_state) = pkg_state else {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        };
        if matches!(pkg_state.as_str(), "preparing" | "blocked")
            || (record.state == "worker_lost" && pkg_state != "ready")
        {
            return reject(tx, TaskFailure::Conflict(TaskConflict::RecoveryBlocked)).await;
        }
    } else if record.state == "worker_lost" {
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT state FROM aw.recovery_packages
             WHERE workspace_id = $1 AND task_id = $2
               AND state IN ('preparing', 'ready', 'blocked')
             FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(task_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        if states.is_empty() || states.iter().any(|state| state != "ready") {
            return reject(tx, TaskFailure::Conflict(TaskConflict::RecoveryBlocked)).await;
        }
    }
    let next = if unfinished_predecessors(&mut tx, workspace_id, task_id).await? > 0 {
        "waiting_dependency"
    } else {
        "todo"
    };
    let mut facts = retire_recovery(&mut tx, workspace_id, task_id, at).await?;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks
         SET state = $4, current_result_id = NULL, current_recovery_id = NULL,
             updated_at = $3, revision = revision + 1
         WHERE workspace_id = $1 AND task_id = $2
         RETURNING revision",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .bind(next)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    facts.push(("task.changed", "task", task_id, revision, "updated"));
    let updated = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &updated).await?;
    commit_reasoned(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::RetryTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: updated.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: Action::TasksAssign.scope(),
            version: revision,
            session_id: None,
            facts,
        },
        Some(reason),
        at,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_proof() -> Proof {
        Proof {
            class: ProofClass::Bearer,
            hex: "0".repeat(64),
            request_id: None,
        }
    }

    fn base_update() -> UpdateTask {
        UpdateTask {
            proof: dummy_proof(),
            workspace_id: [1; 16],
            operation_id: [2; 16],
            task_id: [3; 16],
            expected_revision: 1,
            title: None,
            description: None,
            priority: None,
            acceptance_criteria: None,
            required_capabilities: None,
            parent_task_id: None,
            review_policy: None,
            ownership: None,
            unsupported: false,
        }
    }

    #[test]
    fn update_validation_checks_bounds_and_uniqueness() {
        let mut bad = base_update();
        bad.expected_revision = 0;
        assert_eq!(validate_update(&bad), Err(TaskFailure::InvalidRequest));

        let mut bad = base_update();
        bad.title = Some(String::new());
        assert_eq!(validate_update(&bad), Err(TaskFailure::InvalidRequest));

        let mut bad = base_update();
        bad.priority = Some(101);
        assert_eq!(validate_update(&bad), Err(TaskFailure::InvalidRequest));

        let mut bad = base_update();
        bad.required_capabilities = Some(vec!["rust".to_owned(), "rust".to_owned()]);
        assert_eq!(validate_update(&bad), Err(TaskFailure::InvalidRequest));

        let mut bad = base_update();
        bad.review_policy = Some(ReviewPolicy {
            require_review: true,
            allowed_reviewer_kinds: vec!["human".to_owned(), "human".to_owned()],
            required_check_ids: vec![],
            critical: false,
        });
        assert_eq!(validate_update(&bad), Err(TaskFailure::InvalidRequest));
    }

    #[test]
    fn update_digest_distinguishes_absent_parent_from_null_parent() {
        let absent = base_update();
        let mut cleared = base_update();
        cleared.parent_task_id = Some(None);
        let mut set = base_update();
        set.parent_task_id = Some(Some([9; 16]));

        let d_absent = validate_update(&absent).unwrap();
        let d_cleared = validate_update(&cleared).unwrap();
        let d_set = validate_update(&set).unwrap();
        assert_ne!(d_absent, d_cleared);
        assert_ne!(d_cleared, d_set);
        assert_ne!(d_absent, d_set);
    }

    #[test]
    fn retry_validation_checks_revision_reason_and_recovery_digest() {
        let base = RetryTask {
            proof: dummy_proof(),
            workspace_id: [1; 16],
            operation_id: [2; 16],
            task_id: [3; 16],
            expected_revision: 2,
            reason: "Try again".to_owned(),
            recovery_id: None,
        };
        let (reason, digest_none) = validate_retry(&base).unwrap();
        assert_eq!(reason, "Try again");

        let with_recovery = RetryTask {
            recovery_id: Some([4; 16]),
            ..base
        };
        let (_, digest_some) = validate_retry(&with_recovery).unwrap();
        assert_ne!(digest_none, digest_some);

        let bad_reason = RetryTask {
            proof: dummy_proof(),
            workspace_id: [1; 16],
            operation_id: [2; 16],
            task_id: [3; 16],
            expected_revision: 2,
            reason: "   ".to_owned(),
            recovery_id: None,
        };
        assert_eq!(
            validate_retry(&bad_reason),
            Err(TaskFailure::InvalidRequest)
        );

        let bad_rev = RetryTask {
            proof: dummy_proof(),
            workspace_id: [1; 16],
            operation_id: [2; 16],
            task_id: [3; 16],
            expected_revision: 0,
            reason: "Retry".to_owned(),
            recovery_id: None,
        };
        assert_eq!(validate_retry(&bad_rev), Err(TaskFailure::InvalidRequest));
    }
}
