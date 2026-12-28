//! Resource claims, locks and conflicts. Callers already hold the workspace clock.

use aw_application::task::TaskFailure;
use aw_domain::resource::{self, AccessMode, Assessment, ResourceClass, Scope, WorktreeProof};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

struct Prepared {
    repository_id: Uuid,
    worktree_id: Option<Uuid>,
    branch: Option<String>,
    class: ResourceClass,
    selector: String,
    access: AccessMode,
    proof: WorktreeProof,
}

pub(crate) struct RawDeclaration<'a> {
    pub repository_id: Uuid,
    pub worktree_id: Option<Uuid>,
    pub branch: Option<&'a str>,
    pub kind: &'a str,
    pub path: &'a str,
    pub access: &'a str,
}

pub(crate) struct RecordedConflict {
    pub conflict_id: Uuid,
    pub lock_id: Uuid,
    pub lock_project_id: Uuid,
    pub assessment: &'static str,
    pub reason: String,
    pub blocked_hit: bool,
}

#[derive(Clone)]
pub(crate) struct OverrideBinding {
    pub lock_id: Uuid,
    pub repository_id: Option<Uuid>,
    pub worktree_id: Option<Uuid>,
    pub resource_kind: String,
    pub selector: String,
    pub access_mode: String,
}

struct Hit {
    claim_index: usize,
    lock_id: Uuid,
    lock_project_id: Uuid,
    assessment: Assessment,
    reason: String,
    evidence: Value,
}

pub(crate) struct Acquisition {
    pub conflicts: Vec<RecordedConflict>,
    pub lock_ids: Vec<Uuid>,
    pub blocked: bool,
}

pub(crate) struct Plan {
    prepared: Vec<Prepared>,
    hits: Vec<Hit>,
    pub blocked: bool,
}

pub(crate) async fn plan(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    project_id: Uuid,
    at: OffsetDateTime,
    raw: &[RawDeclaration<'_>],
    override_binding: Option<&OverrideBinding>,
) -> Result<Plan, TaskFailure> {
    if raw.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    let prepared = prepare(tx, workspace_id, project_id, raw).await?;
    let hits = overlaps(tx, workspace_id, at, &prepared).await?;
    if let Some(binding) = override_binding {
        let matches_binding = hits.iter().any(|hit| {
            hit.assessment.blocks()
                && hit.lock_id == binding.lock_id
                && prepared.get(hit.claim_index).is_some_and(|item| {
                    binding.repository_id == Some(item.repository_id)
                        && binding.worktree_id == item.worktree_id
                        && binding.resource_kind == item.class.as_str()
                        && binding.selector == item.selector
                        && binding.access_mode == item.access.as_str()
                })
        });
        if !matches_binding {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
    }
    let override_lock = override_binding.map(|binding| binding.lock_id);
    let blocked = hits
        .iter()
        .any(|hit| hit.assessment.blocks() && Some(hit.lock_id) != override_lock);
    Ok(Plan {
        prepared,
        hits,
        blocked,
    })
}

pub(crate) struct Grant {
    pub lease_id: Option<Uuid>,
    pub expires_at: Option<OffsetDateTime>,
    pub override_lock: Option<Uuid>,
}

pub(crate) async fn commit(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    decided: Plan,
    grant: Grant,
) -> Result<Acquisition, TaskFailure> {
    if decided.prepared.is_empty() {
        return Ok(Acquisition {
            conflicts: Vec::new(),
            lock_ids: Vec::new(),
            blocked: false,
        });
    }
    let blocked = decided.blocked;
    let claim_ids = insert_claims(
        tx,
        workspace_id,
        project_id,
        task_id,
        at,
        &decided.prepared,
        blocked,
    )
    .await?;
    let hits = decided.hits;
    let mut conflicts = Vec::new();
    for hit in &hits {
        let covered =
            !blocked && Some(hit.lock_id) == grant.override_lock && hit.assessment.blocks();
        let blocked_hit = hit.assessment.blocks() && Some(hit.lock_id) != grant.override_lock;
        if hit.assessment == Assessment::Clear || (blocked && !hit.assessment.blocks()) {
            continue;
        }
        let conflict_id = Uuid::new_v4();
        let requesting = claim_ids
            .get(hit.claim_index)
            .copied()
            .ok_or(TaskFailure::Unavailable)?;
        sqlx::query(
            "INSERT INTO aw.resource_conflicts (
                workspace_id, conflict_id, requesting_claim_id, conflicting_lock_id,
                assessment, reason, evidence, revision, occurred_at, resolved_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,1,$8,$9)",
        )
        .bind(workspace_id)
        .bind(conflict_id)
        .bind(requesting)
        .bind(hit.lock_id)
        .bind(hit.assessment.as_str())
        .bind(&hit.reason)
        .bind(&hit.evidence)
        .bind(at)
        .bind(if covered { Some(at) } else { None })
        .execute(&mut **tx)
        .await
        .map_err(|_| TaskFailure::Unavailable)?;
        conflicts.push(RecordedConflict {
            conflict_id,
            lock_id: hit.lock_id,
            lock_project_id: hit.lock_project_id,
            assessment: hit.assessment.as_str(),
            reason: hit.reason.clone(),
            blocked_hit,
        });
    }
    if blocked {
        return Ok(Acquisition {
            conflicts,
            lock_ids: Vec::new(),
            blocked: true,
        });
    }
    let (Some(lease_id), Some(expires_at)) = (grant.lease_id, grant.expires_at) else {
        return Err(TaskFailure::Unavailable);
    };
    let mut lock_ids = Vec::with_capacity(claim_ids.len());
    for claim_id in &claim_ids {
        let lock_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.resource_locks (
                workspace_id, resource_lock_id, task_id, resource_claim_id, lease_id,
                protection, acquired_at, expires_at
             ) VALUES ($1,$2,$3,$4,$5,'advisory',$6,$7)",
        )
        .bind(workspace_id)
        .bind(lock_id)
        .bind(task_id)
        .bind(claim_id)
        .bind(lease_id)
        .bind(at)
        .bind(expires_at)
        .execute(&mut **tx)
        .await
        .map_err(|_| TaskFailure::Unavailable)?;
        lock_ids.push(lock_id);
    }
    Ok(Acquisition {
        conflicts,
        lock_ids,
        blocked: false,
    })
}

async fn prepare(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    project_id: Uuid,
    raw: &[RawDeclaration<'_>],
) -> Result<Vec<Prepared>, TaskFailure> {
    let mut prepared = Vec::with_capacity(raw.len());
    for item in raw {
        let class = ResourceClass::parse(item.kind).ok_or(TaskFailure::InvalidRequest)?;
        let access = AccessMode::parse(item.access).ok_or(TaskFailure::InvalidRequest)?;
        let selector =
            resource::normalize(class, item.path).map_err(|_| TaskFailure::InvalidRequest)?;
        if let Some(branch) = item.branch
            && (branch.is_empty() || branch.chars().count() > 200 || branch.contains('\0'))
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.project_repositories
                WHERE workspace_id = $1 AND project_id = $2 AND repository_id = $3
                  AND archived_at IS NULL
             )",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(item.repository_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| TaskFailure::Unavailable)?;
        if !linked {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let (proof, worktree_id) = match item.worktree_id {
            None => (WorktreeProof::Unknown, None),
            Some(worktree_id) => {
                let status: Option<String> = sqlx::query_scalar(
                    "SELECT verification_status FROM aw.worktrees
                     WHERE workspace_id = $1 AND repository_id = $2 AND worktree_id = $3",
                )
                .bind(workspace_id)
                .bind(item.repository_id)
                .bind(worktree_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|_| TaskFailure::Unavailable)?;
                let Some(status) = status else {
                    return Err(TaskFailure::Unprocessable("invalid_reference"));
                };
                let proof = if status == "verified" {
                    WorktreeProof::Verified
                } else {
                    WorktreeProof::Unknown
                };
                (proof, Some(worktree_id))
            }
        };
        prepared.push(Prepared {
            repository_id: item.repository_id,
            worktree_id,
            branch: item.branch.map(str::to_owned),
            class,
            selector,
            access,
            proof,
        });
    }
    for (index, left) in prepared.iter().enumerate() {
        for right in prepared.iter().skip(index + 1) {
            let assessment = resource::assess(scope_of(left), scope_of(right));
            if assessment.blocks() {
                return Err(TaskFailure::InvalidRequest);
            }
        }
    }
    Ok(prepared)
}

fn scope_of(item: &Prepared) -> Scope<'_> {
    Scope {
        class: item.class,
        selector: &item.selector,
        access: item.access,
        proof: item.proof,
        worktree: item.worktree_id.map(|id| *id.as_bytes()),
        repository: *item.repository_id.as_bytes(),
    }
}

struct HeldLock {
    lock_id: Uuid,
    project_id: Uuid,
    repository_id: Uuid,
    worktree_id: Option<Uuid>,
    kind: String,
    selector: String,
    access: String,
    verification_status: Option<String>,
}

async fn overlaps(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    at: OffsetDateTime,
    prepared: &[Prepared],
) -> Result<Vec<Hit>, TaskFailure> {
    type HeldRow = (
        Uuid,
        Uuid,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        String,
        Option<String>,
    );
    let rows: Vec<HeldRow> = sqlx::query_as(
        "SELECT l.resource_lock_id, c.project_id, c.repository_id, c.worktree_id, c.resource_kind, c.selector,
                c.access_mode, w.verification_status
         FROM aw.resource_locks l
         JOIN aw.resource_claims c
           ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
         LEFT JOIN aw.worktrees w
           ON w.workspace_id = c.workspace_id AND w.repository_id = c.repository_id
          AND w.worktree_id = c.worktree_id
         WHERE l.workspace_id = $1 AND l.released_at IS NULL AND l.expires_at > $2
         ORDER BY l.resource_lock_id
         FOR UPDATE OF l",
    )
    .bind(workspace_id)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(|_| TaskFailure::Unavailable)?;
    let held: Vec<HeldLock> = rows
        .into_iter()
        .map(|row| HeldLock {
            lock_id: row.0,
            project_id: row.1,
            repository_id: row.2.unwrap_or(Uuid::nil()),
            worktree_id: row.3,
            kind: row.4,
            selector: row.5,
            access: row.6,
            verification_status: row.7,
        })
        .collect();
    let mut hits = Vec::new();
    for (claim_index, item) in prepared.iter().enumerate() {
        for lock in &held {
            let Some(class) = ResourceClass::parse(&lock.kind) else {
                continue;
            };
            let Some(access) = AccessMode::parse(&lock.access) else {
                continue;
            };
            let proof = if lock.verification_status.as_deref() == Some("verified")
                && lock.worktree_id.is_some()
            {
                WorktreeProof::Verified
            } else {
                WorktreeProof::Unknown
            };
            let assessment = resource::assess(
                scope_of(item),
                Scope {
                    class,
                    selector: &lock.selector,
                    access,
                    proof,
                    worktree: lock.worktree_id.map(|id| *id.as_bytes()),
                    repository: *lock.repository_id.as_bytes(),
                },
            );
            if assessment == Assessment::Clear {
                continue;
            }
            let identity = match assessment {
                Assessment::Block if item.class.typed() || class.typed() => "logical_exclusive",
                Assessment::Block => "verified_same",
                Assessment::Warn => "verified_distinct",
                Assessment::Indeterminate => "unknown",
                Assessment::Clear => "clear",
            };
            hits.push(Hit {
                claim_index,
                lock_id: lock.lock_id,
                lock_project_id: lock.project_id,
                assessment,
                reason: match assessment {
                    Assessment::Warn => "distinct verified worktrees overlap".to_owned(),
                    Assessment::Indeterminate => {
                        "worktree identity is unknown, not verified".to_owned()
                    }
                    Assessment::Block => "exclusive scope overlaps an active lock".to_owned(),
                    Assessment::Clear => "clear".to_owned(),
                },
                evidence: json!({
                    "protection": "advisory",
                    "identity": identity,
                    "normalization_profile": resource::PROFILE,
                    "requested_selector": item.selector,
                    "held_selector": lock.selector,
                }),
            });
        }
    }
    Ok(hits)
}

async fn insert_claims(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    prepared: &[Prepared],
    retired: bool,
) -> Result<Vec<Uuid>, TaskFailure> {
    let mut ids = Vec::with_capacity(prepared.len());
    for item in prepared {
        let claim_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.resource_claims (
                workspace_id, resource_claim_id, project_id, task_id, repository_id, worktree_id,
                canonical_branch, resource_kind, selector, normalization_profile, access_mode,
                revision, created_at, retired_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,1,$12,$13)",
        )
        .bind(workspace_id)
        .bind(claim_id)
        .bind(project_id)
        .bind(task_id)
        .bind(item.repository_id)
        .bind(item.worktree_id)
        .bind(&item.branch)
        .bind(item.class.as_str())
        .bind(&item.selector)
        .bind(resource::PROFILE)
        .bind(item.access.as_str())
        .bind(at)
        .bind(if retired { Some(at) } else { None })
        .execute(&mut **tx)
        .await
        .map_err(|_| TaskFailure::Unavailable)?;
        ids.push(claim_id);
    }
    Ok(ids)
}

pub(crate) fn conflict_value(
    conflict: &RecordedConflict,
    blocked: bool,
    caller_can_see_lock: bool,
) -> Value {
    let state = if conflict.assessment == "warn" {
        "warning"
    } else if blocked {
        "blocked"
    } else {
        "overridden"
    };
    let related = if caller_can_see_lock {
        json!([{
            "kind": "resource_lock",
            "id": conflict.lock_id.to_string(),
        }])
    } else {
        json!([])
    };
    json!({
        "conflict_id": conflict.conflict_id.to_string(),
        "state": state,
        "reason": conflict.reason,
        "revision": "1",
        "protection": "advisory",
        "related": related,
    })
}

pub(crate) async fn load_override(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    override_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
) -> Result<OverrideBinding, TaskFailure> {
    type OverrideRow = (
        Uuid,
        i64,
        i64,
        String,
        OffsetDateTime,
        String,
        Option<Uuid>,
        String,
        Option<OffsetDateTime>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        String,
    );
    let row: Option<OverrideRow> = sqlx::query_as(
        "SELECT o.task_id, o.conflict_revision, c.revision, o.assessment, o.expires_at,
                    o.reason, p.user_id, p.kind, c.resolved_at, c.conflicting_lock_id,
                    rc.repository_id, rc.worktree_id, rc.resource_kind, rc.selector, rc.access_mode
             FROM aw.resource_conflict_overrides o
             JOIN aw.resource_conflicts c
               ON c.workspace_id = o.workspace_id AND c.conflict_id = o.conflict_id
             JOIN aw.resource_claims rc
               ON rc.workspace_id = o.workspace_id AND rc.resource_claim_id = o.requesting_claim_id
             JOIN aw.principals p
               ON p.workspace_id = o.workspace_id AND p.principal_id = o.authorized_by_principal_id
             WHERE o.workspace_id = $1 AND o.override_id = $2
             FOR UPDATE OF c",
    )
    .bind(workspace_id)
    .bind(override_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| TaskFailure::Unavailable)?;
    let Some((
        bound_task,
        granted_revision,
        current_revision,
        assessment,
        expires,
        reason,
        user_id,
        kind,
        resolved_at,
        lock_id,
        repository_id,
        worktree_id,
        resource_kind,
        selector,
        access_mode,
    )) = row
    else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    if bound_task != task_id || user_id.is_none() || kind != "human" || reason.trim().is_empty() {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    if granted_revision != current_revision {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::Revision,
        ));
    }
    if resolved_at.is_some()
        || expires <= at
        || !matches!(assessment.as_str(), "block" | "indeterminate")
    {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::InvalidTransition,
        ));
    }
    let lock_id = lock_id.ok_or(TaskFailure::Unprocessable("invalid_reference"))?;
    Ok(OverrideBinding {
        lock_id,
        repository_id,
        worktree_id,
        resource_kind,
        selector,
        access_mode,
    })
}
