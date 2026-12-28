//! Task, lease and result adapter. Global session authority precedes the workspace clock.

mod activity;
mod decision;
pub mod disclosure;
mod lifecycle;
mod pages;
mod salvage;

use std::path::PathBuf;

use aw_application::{
    access::{self, Decision},
    context::CheckContext,
    operation::OperationKind,
    task::{
        AcquireTaskLocks, AssignTask, BlockTask, CapabilityReport, ClaimTask, CompleteTask,
        CreateTask, DecideSalvage, EventPoll, EventSnapshot, FailTask, HandoffTask, HoldTask,
        ListConflicts, ListReady, ListTaskLocks, MarkInbox, Negotiate, OverrideConflict, Proof,
        ProofClass, ProposeSalvage, PublishResult, ReadLease, ReadOperation, ReadRecovery,
        ReadResult, ReadTask, ReleaseLease, ReleaseLock, RenewLease, ReplaceDependencies,
        ResumeTask, RetryTask, ReviewPolicy, SaveCheckpoint, SendMessage, StartTask, Subscribe,
        TaskConflict, TaskDecision, TaskFailure, TaskOutcome, TaskStore, UnblockTask, Unsubscribe,
        UpdateTask, check_versions,
    },
};
use aw_domain::{
    graph,
    identity::{Action, CredentialClass, PrincipalKind},
    registry::CHILD_LIFETIME_HOURS,
    resource::OVERRIDE_SECONDS,
    task::{self, LEASE_SECONDS, RenewIdle},
    workspace::Role,
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use subtle::ConstantTimeEq;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::credential::{CredentialDigest, CredentialKind, OpaqueProof};
use crate::outbox::{self, Audit, Fact, Receipt};
use crate::quota;
use crate::resource::{self, RawDeclaration};

#[derive(Clone)]
pub struct TaskAdapter {
    pool: PgPool,
    artifact_root: Option<PathBuf>,
}

/// Scheduling hint only. Restarting a scan from the oldest deadline is safe.
#[derive(Default)]
pub struct LeaseExpiryScan {
    after: Option<(OffsetDateTime, Uuid, Uuid)>,
    through: Option<OffsetDateTime>,
}

impl TaskAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            artifact_root: None,
        }
    }

    pub fn with_artifact_root(mut self, artifact_root: Option<PathBuf>) -> Self {
        self.artifact_root = artifact_root;
        self
    }

    /// Scan one page of the expiry index without locking leases ahead of their
    /// workspace clocks. A bad row or a busy clock must not pin the first page.
    pub async fn expire_due_leases(
        &self,
        scan: &mut LeaseExpiryScan,
    ) -> Result<usize, TaskFailure> {
        const BATCH: i64 = 32;
        // Freeze the sweep at the first page's database time. Newly due leases
        // cannot keep extending the range ahead of an earlier failed candidate.
        let candidates: Vec<(OffsetDateTime, Uuid, Uuid, Uuid, OffsetDateTime)> = sqlx::query_as(
            "SELECT expires_at, workspace_id, task_id, lease_id, sweep.cutoff
             FROM aw.task_leases
             CROSS JOIN (SELECT COALESCE($5::timestamptz, statement_timestamp()) AS cutoff) sweep
             WHERE ended_at IS NULL AND expires_at <= sweep.cutoff
               AND (expires_at, workspace_id, task_id) >
                   (COALESCE($1::timestamptz, '-infinity'::timestamptz), $2, $3)
             ORDER BY expires_at, workspace_id, task_id LIMIT $4",
        )
        .bind(scan.after.map(|key| key.0))
        .bind(scan.after.map(|key| key.1))
        .bind(scan.after.map(|key| key.2))
        .bind(BATCH)
        .bind(scan.through)
        .fetch_all(&self.pool)
        .await
        .map_err(unavailable)?;
        let last_page = candidates.len() < BATCH as usize;
        let mut expired = 0;
        let mut failure = None;
        for (deadline, workspace, task, lease, cutoff) in candidates {
            // Advance before the await so a cancelled tick can move past a
            // blocked clock. Any uncommitted candidate returns on the next sweep.
            scan.through = Some(cutoff);
            scan.after = Some((deadline, workspace, task));
            match self.expire_candidate(workspace, task, lease).await {
                Ok(true) => expired += 1,
                Ok(false) => {}
                Err(error) => failure = Some(error),
            }
        }
        if last_page {
            *scan = LeaseExpiryScan::default();
        }
        failure.map_or(Ok(expired), Err)
    }

    async fn expire_candidate(
        &self,
        workspace_id: Uuid,
        task_id: Uuid,
        lease_id: Uuid,
    ) -> Result<bool, TaskFailure> {
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        lock_clock(&mut tx, workspace_id, true).await?;
        let at = decision_time(&mut tx).await?;
        let Some(rows) =
            expire_matching_lease(&mut tx, workspace_id, task_id, Some(lease_id), at).await?
        else {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(false);
        };
        outbox::insert_lease_expiry(&mut tx, workspace_id, lease_id, at, &outbox_facts(&rows))
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(true)
    }
}

pub(crate) fn unavailable(_: sqlx::Error) -> TaskFailure {
    TaskFailure::Unavailable
}

pub(crate) fn uuid_of(id: [u8; 16]) -> Uuid {
    Uuid::from_bytes(id)
}

pub(crate) fn format_ts(value: OffsetDateTime) -> String {
    let utc = value.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        utc.year(),
        u8::from(utc.month()),
        utc.day(),
        utc.hour(),
        utc.minute(),
        utc.second(),
        utc.microsecond()
    )
}

pub(crate) fn fingerprint(kind: &str, body: &Value) -> Result<[u8; 32], TaskFailure> {
    let canonical = serde_json::to_vec(body).map_err(|_| TaskFailure::Unavailable)?;
    let mut sha = Sha256::new();
    sha.update(kind.as_bytes());
    sha.update([0]);
    sha.update(canonical);
    Ok(sha.finalize().into())
}

pub(crate) fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && bool::from(left.ct_eq(right))
}

pub(crate) fn context_version(task_id: Uuid, revision: i64, epoch: i64, material: &str) -> String {
    let mut sha = Sha256::new();
    sha.update(b"aw/context/v1\0");
    sha.update(task_id.as_bytes());
    sha.update(revision.to_le_bytes());
    sha.update(epoch.to_le_bytes());
    if !material.is_empty() {
        sha.update([0]);
        sha.update(material.as_bytes());
    }
    let mut encoded = String::from("v1.");
    for byte in sha.finalize() {
        encoded.push_str(&format!("{byte:02x}"));
    }
    encoded
}

pub(crate) fn read_scopes(value: &Value) -> Vec<String> {
    value
        .get("scopes")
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

fn string_list(value: &Value) -> Vec<String> {
    value
        .get("items")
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

fn class_of(class: ProofClass) -> CredentialClass {
    match class {
        ProofClass::WebSession => CredentialClass::WebSession,
        ProofClass::Bearer => CredentialClass::Bearer,
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Access {
    pub(crate) principal_id: Uuid,
    pub(crate) kind: PrincipalKind,
    pub(crate) class: ProofClass,
    pub(crate) role: Option<Role>,
    pub(crate) owner_role: Option<Role>,
    pub(crate) owner_principal_id: Option<Uuid>,
    pub(crate) scopes: Vec<String>,
    pub(crate) token_id: Option<Uuid>,
    pub(crate) user_id: Option<Uuid>,
    pub(crate) web_session_id: Option<Uuid>,
    /// Ingress UUID for rows written in this transaction. Disclosure reloads leave it unset.
    pub(crate) request_id: Option<Uuid>,
}

impl Access {
    pub(crate) fn allows(&self, action: Action) -> bool {
        let owner_role = if self.kind == PrincipalKind::Agent {
            self.owner_role
        } else {
            self.role
        };
        access::task_decision(
            self.kind,
            class_of(self.class),
            self.role,
            owner_role,
            &self.scopes,
            action,
        ) == Decision::Allow
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Gate {
    Allowed,
    Hidden,
    Denied,
}

async fn lock_clock(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    exclusive: bool,
) -> Result<(), TaskFailure> {
    let sql = if exclusive {
        "SELECT workspace_id FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE"
    } else {
        "SELECT workspace_id FROM aw.workspace_clocks WHERE workspace_id = $1 FOR SHARE"
    };
    sqlx::query(sql)
        .bind(workspace_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::NotFound)?;
    Ok(())
}

async fn decision_time(tx: &mut Transaction<'_, Postgres>) -> Result<OffsetDateTime, TaskFailure> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
}

async fn authz_epoch(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
) -> Result<i64, TaskFailure> {
    sqlx::query_scalar("SELECT authz_epoch FROM aw.workspace_clocks WHERE workspace_id = $1")
        .bind(workspace_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
}

async fn membership_role(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> Result<Option<Role>, TaskFailure> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM aw.memberships
         WHERE workspace_id = $1 AND principal_id = $2 AND removed_at IS NULL",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(role.as_deref().and_then(Role::parse))
}

/// An agent whose own record and lineage currently carry authority.
pub(crate) struct LiveAgent {
    pub owner: Uuid,
    pub root: Uuid,
    /// Agents from this one up to the root, both included.
    pub depth: i64,
    /// Earliest lifetime end in the lineage.
    pub until: Option<OffsetDateTime>,
}

/// Load an agent that may act now. Call it under the workspace clock lock.
///
/// The agent itself must be active. It and every ancestor must be enabled, unexpired
/// and of one owner. A child lasts at most `CHILD_LIFETIME_HOURS`, also when its row
/// stores no lifetime. The lifecycle of an ancestor does not cascade: the
/// specification lets independent children continue after a parent fails.
pub(crate) async fn live_agent(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
) -> Result<Option<LiveAgent>, sqlx::Error> {
    let row: Option<(Uuid, Uuid, i64, Option<OffsetDateTime>)> = sqlx::query_as(
        "WITH RECURSIVE lineage AS (
            SELECT agent_id, parent_agent_id, lifecycle, lifetime_ends_at, created_at,
                   1::bigint AS depth
            FROM aw.agents WHERE workspace_id = $1 AND agent_id = $2
            UNION ALL
            SELECT a.agent_id, a.parent_agent_id, a.lifecycle, a.lifetime_ends_at, a.created_at,
                   l.depth + 1
            FROM aw.agents a JOIN lineage l ON a.agent_id = l.parent_agent_id
            WHERE a.workspace_id = $1 AND l.depth < 8
         ), bounded AS (
            SELECT l.agent_id, l.parent_agent_id, l.lifecycle, l.depth,
                   p.owner_principal_id, p.disabled_at,
                   CASE WHEN l.parent_agent_id IS NULL THEN l.lifetime_ends_at
                        ELSE LEAST(l.lifetime_ends_at, l.created_at + $3 * interval '1 hour')
                   END AS ends_at
            FROM lineage l
            JOIN aw.principals p ON p.workspace_id = $1 AND p.principal_id = l.agent_id
         )
         SELECT (array_agg(owner_principal_id ORDER BY depth))[1] AS owner,
                (array_agg(agent_id ORDER BY depth DESC))[1] AS root,
                max(depth) AS depth, min(ends_at) AS until
         FROM bounded
         HAVING bool_or(parent_agent_id IS NULL)
            AND bool_and(depth > 1 OR lifecycle = 'active')
            AND bool_and(disabled_at IS NULL AND owner_principal_id IS NOT NULL)
            AND count(DISTINCT owner_principal_id) = 1
            AND bool_and(ends_at IS NULL OR ends_at > clock_timestamp())",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .bind(CHILD_LIFETIME_HOURS)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(owner, root, depth, until)| LiveAgent {
        owner,
        root,
        depth,
        until,
    }))
}

fn proof_digest(proof: &Proof) -> Result<CredentialDigest, TaskFailure> {
    let kind = match proof.class {
        ProofClass::Bearer => CredentialKind::Bearer,
        ProofClass::WebSession => CredentialKind::WebSession,
    };
    OpaqueProof::parse(kind, &proof.hex)
        .map(|proof| proof.digest())
        .map_err(|_| TaskFailure::InvalidCredential)
}

async fn load_access(
    tx: &mut Transaction<'_, Postgres>,
    class: ProofClass,
    digest: &CredentialDigest,
    workspace_id: Uuid,
    at: OffsetDateTime,
    write: bool,
) -> Result<Access, TaskFailure> {
    match class {
        ProofClass::Bearer => load_bearer(tx, digest, workspace_id, at, write).await,
        ProofClass::WebSession => load_session(tx, digest, workspace_id, at).await,
    }
}

/// Load a live bearer. A disabled account ends the tokens of its human and of every
/// agent that human owns; a service principal belongs to no account.
#[allow(clippy::type_complexity)]
async fn load_bearer(
    tx: &mut Transaction<'_, Postgres>,
    digest: &CredentialDigest,
    workspace_id: Uuid,
    at: OffsetDateTime,
    write: bool,
) -> Result<Access, TaskFailure> {
    let lock = if write {
        "FOR UPDATE OF t"
    } else {
        "FOR SHARE OF t"
    };
    let sql = format!(
        "SELECT t.workspace_id, t.api_token_id, t.principal_id, t.permission_ceiling,
                (t.expires_at > $2 AND t.revoked_at IS NULL AND p.disabled_at IS NULL
                    AND NOT EXISTS (
                        SELECT 1 FROM aw.principals h
                        JOIN aw.human_users u ON u.user_id = h.user_id
                        WHERE h.workspace_id = p.workspace_id
                          AND h.principal_id = COALESCE(p.owner_principal_id, p.principal_id)
                          AND u.disabled_at IS NOT NULL)),
                p.kind, p.user_id, p.owner_principal_id
         FROM aw.api_tokens t
         JOIN aw.principals p ON p.workspace_id = t.workspace_id AND p.principal_id = t.principal_id
         WHERE t.secret_hash = $1 {lock}"
    );
    let row: Option<(
        Uuid,
        Uuid,
        Uuid,
        Value,
        bool,
        String,
        Option<Uuid>,
        Option<Uuid>,
    )> = sqlx::query_as(sqlx::AssertSqlSafe(&*sql))
        .bind(digest.as_storage_bytes().as_slice())
        .bind(at)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    let Some((bound, token_id, principal_id, ceiling, live, kind, user_id, owner)) = row else {
        return Err(TaskFailure::InvalidCredential);
    };
    if bound != workspace_id {
        return Err(TaskFailure::NotFound);
    }
    if !live {
        return Err(TaskFailure::InvalidCredential);
    }
    let kind = match kind.as_str() {
        "agent" => PrincipalKind::Agent,
        "service" => PrincipalKind::Service,
        _ => PrincipalKind::Human,
    };
    let (role, owner_role) = match kind {
        PrincipalKind::Human => {
            let role = membership_role(tx, workspace_id, principal_id).await?;
            if role.is_none() {
                return Err(TaskFailure::NotFound);
            }
            (role, role)
        }
        PrincipalKind::Agent => {
            let Some(owner) = owner else {
                return Err(TaskFailure::PermissionDenied);
            };
            let owner_role = membership_role(tx, workspace_id, owner).await?;
            if owner_role.is_none() {
                return Err(TaskFailure::PermissionDenied);
            }
            live_agent(tx, workspace_id, principal_id)
                .await
                .map_err(unavailable)?
                .ok_or(TaskFailure::InvalidCredential)?;
            (None, owner_role)
        }
        PrincipalKind::Service => (None, None),
    };
    let mut scopes = read_scopes(&ceiling);
    if kind == PrincipalKind::Agent {
        scopes = intersect_agent_ceiling(tx, workspace_id, principal_id, scopes).await?;
    }
    Ok(Access {
        principal_id,
        kind,
        class: ProofClass::Bearer,
        role,
        owner_role,
        owner_principal_id: owner,
        scopes,
        token_id: Some(token_id),
        user_id,
        web_session_id: None,
        request_id: None,
    })
}

/// `NULL` agent ceiling means the agent was not narrowed. A stored value can only
/// restrict the credential ceiling; it never adds a scope the token lacks.
pub(crate) async fn intersect_agent_ceiling(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    token_scopes: Vec<String>,
) -> Result<Vec<String>, TaskFailure> {
    let ceiling: Option<Value> = sqlx::query_scalar(
        "SELECT permission_ceiling FROM aw.agents WHERE workspace_id = $1 AND agent_id = $2",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .flatten();
    Ok(match ceiling {
        None => token_scopes,
        Some(value) => {
            let allowed = read_scopes(&value);
            token_scopes
                .into_iter()
                .filter(|scope| allowed.iter().any(|item| item == scope))
                .collect()
        }
    })
}

/// Browser mutations and outbound reads acquire the same locks in the same order.
/// The second lookup after the workspace lock still checks proof and deadlines.
async fn lock_browser_authority(
    tx: &mut Transaction<'_, Postgres>,
    digest: &CredentialDigest,
    write: bool,
) -> Result<(Uuid, OffsetDateTime), TaskFailure> {
    let hash = digest.as_storage_bytes().as_slice();
    let account: Uuid = sqlx::query_scalar(
        "SELECT u.user_id FROM aw.human_users u
         JOIN aw.web_sessions s ON s.user_id = u.user_id
         WHERE s.secret_hash = $1 AND u.disabled_at IS NULL FOR SHARE OF u",
    )
    .bind(hash)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::InvalidCredential)?;
    let sql = if write {
        "SELECT LEAST(expires_at, idle_expires_at) FROM aw.web_sessions
         WHERE user_id = $1 AND secret_hash = $2 AND revoked_at IS NULL FOR UPDATE"
    } else {
        "SELECT LEAST(expires_at, idle_expires_at) FROM aw.web_sessions
         WHERE user_id = $1 AND secret_hash = $2 AND revoked_at IS NULL FOR SHARE"
    };
    let deadline = sqlx::query_scalar(sql)
        .bind(account)
        .bind(hash)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::InvalidCredential)?;
    Ok((account, deadline))
}

async fn load_session(
    tx: &mut Transaction<'_, Postgres>,
    digest: &CredentialDigest,
    workspace_id: Uuid,
    at: OffsetDateTime,
) -> Result<Access, TaskFailure> {
    let row: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
        "SELECT s.web_session_id, s.user_id,
                (s.revoked_at IS NULL AND s.expires_at > $2 AND s.idle_expires_at > $2
                    AND u.disabled_at IS NULL)
         FROM aw.web_sessions s
         JOIN aw.human_users u ON u.user_id = s.user_id
         WHERE s.secret_hash = $1",
    )
    .bind(digest.as_storage_bytes().as_slice())
    .bind(at)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((session_id, user_id, live)) = row else {
        return Err(TaskFailure::InvalidCredential);
    };
    if !live {
        return Err(TaskFailure::InvalidCredential);
    }
    let principal: Option<Uuid> = sqlx::query_scalar(
        "SELECT principal_id FROM aw.principals
         WHERE workspace_id = $1 AND user_id = $2 AND kind = 'human' AND disabled_at IS NULL",
    )
    .bind(workspace_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some(principal_id) = principal else {
        return Err(TaskFailure::NotFound);
    };
    let role = membership_role(tx, workspace_id, principal_id).await?;
    if role.is_none() {
        return Err(TaskFailure::NotFound);
    }
    Ok(Access {
        principal_id,
        kind: PrincipalKind::Human,
        class: ProofClass::WebSession,
        role,
        owner_role: role,
        owner_principal_id: None,
        scopes: Vec::new(),
        token_id: None,
        user_id: Some(user_id),
        web_session_id: Some(session_id),
        request_id: None,
    })
}

pub(crate) async fn gate_project(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    project_id: Uuid,
    action: Action,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    Ok(
        disclosure::gate_project_visibility(tx, access, workspace_id, project_id, &[action], at)
            .await?
            .gate,
    )
}

pub(crate) fn apply_gate(gate: Gate) -> Result<(), TaskFailure> {
    match gate {
        Gate::Allowed => Ok(()),
        Gate::Hidden => Err(TaskFailure::NotFound),
        Gate::Denied => Err(TaskFailure::PermissionDenied),
    }
}

struct TaskRecord {
    project_id: Uuid,
    title: String,
    description: String,
    priority: i32,
    state: String,
    revision: i64,
    author_id: Uuid,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    current_result_id: Option<Uuid>,
    acceptance: Value,
    capabilities: Value,
    review_policy: Value,
    parent_task_id: Option<Uuid>,
    last_lease_generation: i64,
    archived_at: Option<OffsetDateTime>,
}

#[allow(clippy::type_complexity)]
async fn load_task(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    write: bool,
) -> Result<Option<TaskRecord>, TaskFailure> {
    let sql = if write {
        "SELECT project_id, title, description, priority, state, revision, created_by_principal_id,
                created_at, updated_at, current_result_id, acceptance_criteria, required_capabilities,
                review_policy, parent_task_id, last_lease_generation, archived_at
         FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2 FOR UPDATE"
    } else {
        "SELECT project_id, title, description, priority, state, revision, created_by_principal_id,
                created_at, updated_at, current_result_id, acceptance_criteria, required_capabilities,
                review_policy, parent_task_id, last_lease_generation, archived_at
         FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2 FOR SHARE"
    };
    let row: Option<(
        Uuid,
        String,
        String,
        i32,
        String,
        i64,
        Uuid,
        OffsetDateTime,
        OffsetDateTime,
        Option<Uuid>,
        Value,
        Value,
        Value,
        Option<Uuid>,
        i64,
        Option<OffsetDateTime>,
    )> = sqlx::query_as(sql)
        .bind(workspace_id)
        .bind(task_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(row.map(|row| TaskRecord {
        project_id: row.0,
        title: row.1,
        description: row.2,
        priority: row.3,
        state: row.4,
        revision: row.5,
        author_id: row.6,
        created_at: row.7,
        updated_at: row.8,
        current_result_id: row.9,
        acceptance: row.10,
        capabilities: row.11,
        review_policy: row.12,
        parent_task_id: row.13,
        last_lease_generation: row.14,
        archived_at: row.15,
    }))
}

async fn actor_value(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    principal_id: Uuid,
    session_id: Option<Uuid>,
) -> Result<Value, TaskFailure> {
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, owner_principal_id FROM aw.principals
         WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((kind, owner)) = row else {
        return Ok(Value::Null);
    };
    let mut actor = json!({
        "principal_id": principal_id.to_string(),
        "kind": kind,
    });
    if let Some(owner) = owner {
        actor["owner_id"] = json!(owner.to_string());
    }
    if let Some(session_id) = session_id {
        actor["session_id"] = json!(session_id.to_string());
    }
    Ok(actor)
}

fn result_document(
    result_id: Uuid,
    task_id: Uuid,
    attempt_id: Uuid,
    version: i64,
    summary: String,
    author: Value,
    published_at: OffsetDateTime,
) -> Value {
    json!({
        "result_id": result_id.to_string(),
        "task_id": task_id.to_string(),
        "attempt_id": attempt_id.to_string(),
        "revision": version.to_string(),
        "summary": summary,
        "author": author,
        "created_at": format_ts(published_at),
    })
}

async fn task_document(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    record: &TaskRecord,
) -> Result<Value, TaskFailure> {
    let author = actor_value(tx, workspace_id, record.author_id, None).await?;
    let assigned: Option<Uuid> = sqlx::query_scalar(
        "SELECT assignee_principal_id FROM aw.task_assignments
         WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let lease: Option<Uuid> = sqlx::query_scalar(
        "SELECT lease_id FROM aw.task_leases
         WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let dependencies: Vec<Uuid> = sqlx::query_scalar(
        "SELECT predecessor_task_id FROM aw.task_dependencies
         WHERE workspace_id = $1 AND task_id = $2 ORDER BY predecessor_task_id",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let hold: Option<(String, OffsetDateTime, Uuid, String, Option<OffsetDateTime>)> =
        sqlx::query_as(
            "SELECT reason, placed_at, placed_by_principal_id, lease_disposition, renew_until
         FROM aw.task_holds WHERE workspace_id = $1 AND task_id = $2 AND cleared_at IS NULL",
        )
        .bind(workspace_id)
        .bind(task_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    let hold_json = match hold {
        Some((reason, placed_at, placed_by, disposition, renew_until)) => {
            let mut value = json!({
                "reason": reason,
                "placed_at": format_ts(placed_at),
                "placed_by": actor_value(tx, workspace_id, placed_by, None).await?,
                "lease_disposition": disposition,
            });
            if let Some(renew_until) = renew_until {
                value["retain_until"] = json!(format_ts(renew_until));
            }
            value
        }
        None => Value::Null,
    };
    let mut document = json!({
        "task_id": task_id.to_string(),
        "project_id": record.project_id.to_string(),
        "revision": record.revision.to_string(),
        "status": record.state,
        "title": record.title,
        "description": record.description,
        "priority": record.priority,
        "author": author,
        "updated_at": format_ts(record.updated_at),
        "created_at": format_ts(record.created_at),
        "required_capabilities": string_list(&record.capabilities),
        "acceptance_criteria": string_list(&record.acceptance),
        "dependency_ids": dependencies.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "hold": hold_json,
        "assigned_principal_id": assigned.map(|id| id.to_string()),
        "active_lease_id": lease.map(|id| id.to_string()),
    });
    if let Some(parent) = record.parent_task_id {
        document["parent_task_id"] = json!(parent.to_string());
    }
    if record.review_policy.get("require_review").is_some() {
        document["review_policy"] = record.review_policy.clone();
    }
    if let Some(result_id) = record.current_result_id {
        document["result_id"] = json!(result_id.to_string());
    }
    if let Some(archived_at) = record.archived_at {
        document["archived_at"] = json!(format_ts(archived_at));
    }
    Ok(document)
}

struct LiveLease {
    lease_id: Uuid,
    attempt_id: Uuid,
    generation: i64,
    revision: i64,
    state: String,
    issued_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    owner_id: Uuid,
    session_id: Option<Uuid>,
    token_id: Option<Uuid>,
    user_id: Option<Uuid>,
    web_session_id: Option<Uuid>,
}

#[allow(clippy::type_complexity)]
async fn live_lease(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<Option<LiveLease>, TaskFailure> {
    let row: Option<(
        Uuid,
        Uuid,
        i64,
        i64,
        String,
        OffsetDateTime,
        OffsetDateTime,
        Uuid,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT l.lease_id, l.attempt_id, l.generation, l.revision, l.state, l.issued_at, l.expires_at,
                a.owner_principal_id, a.session_id, a.api_token_id, a.user_id, a.web_session_id
         FROM aw.task_leases l
         JOIN aw.task_attempts a ON a.workspace_id = l.workspace_id AND a.attempt_id = l.attempt_id
         WHERE l.workspace_id = $1 AND l.task_id = $2 AND l.ended_at IS NULL
         FOR UPDATE OF l, a",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(row.map(|row| LiveLease {
        lease_id: row.0,
        attempt_id: row.1,
        generation: row.2,
        revision: row.3,
        state: row.4,
        issued_at: row.5,
        expires_at: row.6,
        owner_id: row.7,
        session_id: row.8,
        token_id: row.9,
        user_id: row.10,
        web_session_id: row.11,
    }))
}

fn binding_matches(access: &Access, lease: &LiveLease) -> bool {
    if lease.owner_id != access.principal_id || lease.state != "active" {
        return false;
    }
    match access.class {
        ProofClass::Bearer => lease.token_id == access.token_id && lease.user_id.is_none(),
        ProofClass::WebSession => {
            lease.web_session_id == access.web_session_id && lease.token_id.is_none()
        }
    }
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
    .map_err(unavailable)
}

async fn unfinished_predecessors(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<i64, TaskFailure> {
    sqlx::query_scalar(
        "SELECT count(*) FROM aw.task_dependencies d
         JOIN aw.tasks predecessor
           ON predecessor.workspace_id = d.workspace_id AND predecessor.task_id = d.predecessor_task_id
         WHERE d.workspace_id = $1 AND d.task_id = $2 AND predecessor.state <> 'done'",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn open_session(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    token_id: Uuid,
    session_id: Uuid,
) -> Result<bool, TaskFailure> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM aw.agent_sessions
         WHERE workspace_id = $1 AND session_id = $2 AND agent_id = $3 AND api_token_id = $4
           AND ended_at IS NULL)",
    )
    .bind(workspace_id)
    .bind(session_id)
    .bind(agent_id)
    .bind(token_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

struct Effect<'a> {
    kind: OperationKind,
    fingerprint: &'a [u8],
    target_id: Uuid,
    project_id: Uuid,
    status: u16,
    body: Value,
    target_type: &'static str,
    succeeded: bool,
    action: &'a str,
    version: i64,
    session_id: Option<Uuid>,
    facts: Vec<(&'a str, &'a str, Uuid, i64, &'a str)>,
}

async fn commit_effect(
    tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    effect: Effect<'_>,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    commit_reasoned(tx, access, workspace_id, operation_id, effect, None, at).await
}

/// `commit_effect` with the caller's stated reason in the audit record.
async fn commit_reasoned(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    effect: Effect<'_>,
    reason: Option<&str>,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id,
            actor_id: access.principal_id,
            operation_id,
            kind: effect.kind,
            fingerprint: effect.fingerprint,
            target_type: effect.target_type,
            target_id: effect.target_id,
            status: i32::from(effect.status),
            body: &effect.body,
            succeeded: effect.succeeded,
            at,
        },
    )
    .await
    .map_err(unavailable)?;
    outbox::insert_audit(
        &mut tx,
        Audit {
            workspace_id,
            project_id: Some(effect.project_id),
            actor_id: access.principal_id,
            session_id: effect.session_id,
            operation_id: Some(operation_id),
            target_type: "task",
            target_id: effect.target_id,
            target_version: effect.version,
            action: effect.action,
            result: if effect.succeeded {
                "succeeded"
            } else {
                "denied"
            },
            reason,
            at,
            request_id: access.request_id,
        },
    )
    .await
    .map_err(unavailable)?;
    let facts = outbox_facts(&effect.facts);
    outbox::insert_facts(
        &mut tx,
        outbox::OutboxWrite {
            workspace_id,
            project_id: Some(effect.project_id),
            actor_id: access.principal_id,
            session_id: effect.session_id,
            operation_id,
            at,
            facts: &facts,
        },
    )
    .await
    .map_err(unavailable)?;
    let body_json = serde_json::to_string(&effect.body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: effect.status,
        body_json,
        replay: false,
    })
}

#[allow(clippy::type_complexity)]
pub(crate) async fn replay(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    fingerprint: &[u8],
    at: OffsetDateTime,
) -> Result<Option<TaskOutcome>, TaskFailure> {
    let row: Option<(
        Vec<u8>,
        Option<i32>,
        Option<Value>,
        Option<OffsetDateTime>,
        OffsetDateTime,
        Option<String>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT request_fingerprint, response_status, response_body, compacted_at,
                    result_expires_at, target_type, target_id
             FROM aw.operations
             WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3
             FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(access.principal_id)
    .bind(operation_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((stored, status, body, compacted, expires, target_type, target_id)) = row else {
        return Ok(None);
    };
    if !same_bytes(&stored, fingerprint) {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::Idempotency,
        ));
    }
    if compacted.is_some() || body.is_none() || expires <= at {
        return Err(TaskFailure::Gone("idempotency_expired"));
    }
    if target_type.as_deref() == Some("task")
        && let Some(target_id) = target_id
    {
        let Some(record) = load_task(tx, workspace_id, target_id, false).await? else {
            return Err(TaskFailure::NotFound);
        };
        apply_gate(
            gate_project(
                tx,
                access,
                workspace_id,
                record.project_id,
                Action::TasksRead,
                at,
            )
            .await?,
        )?;
    }
    let body = body.ok_or(TaskFailure::Gone("idempotency_expired"))?;
    Ok(Some(TaskOutcome {
        status: u16::try_from(status.unwrap_or(409)).unwrap_or(409),
        body_json: serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?,
        replay: true,
    }))
}

pub(crate) fn failure_body(failure: TaskFailure) -> Value {
    json!({
        "error": { "code": failure.code(), "message": failure.message() }
    })
}

struct ClosedAttempt {
    recovery_id: Uuid,
    lease_id: Uuid,
    lease_revision: i64,
}

type FactRow = (&'static str, &'static str, Uuid, i64, &'static str);

fn outbox_facts<'a>(rows: &[(&'a str, &'a str, Uuid, i64, &'a str)]) -> Vec<Fact<'a>> {
    rows.iter()
        .map(|fact| Fact {
            event_type: fact.0,
            aggregate_type: fact.1,
            aggregate_id: fact.2,
            aggregate_version: fact.3,
            change: fact.4,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn close_lease(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    lease_state: &str,
    end_reason: &str,
    cause: &str,
) -> Result<Option<ClosedAttempt>, TaskFailure> {
    let Some(lease) = live_lease(tx, workspace_id, task_id).await? else {
        return Ok(None);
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
    .bind(lease.lease_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE aw.task_leases
         SET state = $4, ended_at = $3, end_reason = $5
         WHERE workspace_id = $1 AND lease_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(lease.lease_id)
    .bind(at)
    .bind(lease_state)
    .bind(end_reason)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE aw.task_attempts SET ended_at = $3, end_reason = $4
         WHERE workspace_id = $1 AND attempt_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(lease.attempt_id)
    .bind(at)
    .bind(end_reason)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    #[allow(clippy::type_complexity)]
    let evidence: Option<(Option<Uuid>, Option<String>, Option<Uuid>, i64)> = sqlx::query_as(
        "SELECT a.current_checkpoint_id, c.recovery_completeness, c.git_link_id,
                (SELECT count(*) FROM aw.checkpoint_artifacts art
                 WHERE c.checkpoint_id IS NOT NULL AND art.workspace_id = c.workspace_id
                   AND art.checkpoint_id = c.checkpoint_id)
         FROM aw.task_attempts a
         LEFT JOIN aw.checkpoints c
           ON c.workspace_id = a.workspace_id AND c.checkpoint_id = a.current_checkpoint_id
         WHERE a.workspace_id = $1 AND a.attempt_id = $2",
    )
    .bind(workspace_id)
    .bind(lease.attempt_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let (checkpoint_id, completeness) = match evidence {
        Some((Some(checkpoint_id), Some(recorded), git_link, artifacts)) => {
            let verified = git_link.is_some() || artifacts > 0;
            let completeness = if verified || recorded == "partial" {
                "partial"
            } else {
                "unknown"
            };
            (Some(checkpoint_id), completeness)
        }
        _ => (None, "unknown"),
    };
    let recovery_id = Uuid::new_v4();
    let missing = json!({
        "items": ["artifact bytes were not verified", "git evidence is absent"]
    });
    sqlx::query(
        "INSERT INTO aw.recovery_packages (
            workspace_id, recovery_package_id, task_id, attempt_id, checkpoint_id, state,
            completeness, observed_loss_cause, missing_evidence, revision, created_at, updated_at
         ) VALUES ($1,$2,$3,$4,$5,'blocked',$6,$7,$8,1,$9,$9)",
    )
    .bind(workspace_id)
    .bind(recovery_id)
    .bind(task_id)
    .bind(lease.attempt_id)
    .bind(checkpoint_id)
    .bind(completeness)
    .bind(cause)
    .bind(&missing)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (kind, reason) in [
        ("artifact_bytes", "artifact bytes were not verified"),
        ("git", "git evidence is absent"),
    ] {
        sqlx::query(
            "INSERT INTO aw.recovery_components (
                workspace_id, recovery_package_id, component_id, component_kind, status, reason
             ) VALUES ($1,$2,$3,$4,'unknown',$5)",
        )
        .bind(workspace_id)
        .bind(recovery_id)
        .bind(Uuid::new_v4())
        .bind(kind)
        .bind(reason)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    sqlx::query(
        "INSERT INTO aw.jobs (
            workspace_id, job_id, job_kind, dedup_key, arguments, state, max_attempts, next_run_at, created_at
         ) VALUES ($1,$2,'task_recovery',$3,$4,'ready',5,$5,$5)",
    )
    .bind(workspace_id)
    .bind(Uuid::new_v4())
    .bind(lease.attempt_id.to_string())
    .bind(json!({
        "recovery_package_id": recovery_id.to_string(),
        "task_id": task_id.to_string(),
        "attempt_id": lease.attempt_id.to_string()
    }))
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(Some(ClosedAttempt {
        recovery_id,
        lease_id: lease.lease_id,
        lease_revision: lease.revision,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn finish_loss(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    lease_state: &'static str,
    end_reason: &str,
    cause: &str,
    lease_event: &'static str,
) -> Result<Option<Vec<FactRow>>, TaskFailure> {
    let Some(closed) = close_lease(
        tx,
        workspace_id,
        task_id,
        at,
        lease_state,
        end_reason,
        cause,
    )
    .await?
    else {
        return Ok(None);
    };
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks
         SET state = 'worker_lost', revision = revision + 1, updated_at = $3, current_recovery_id = $4
         WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .bind(closed.recovery_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(Some(vec![
        (
            lease_event,
            "lease",
            closed.lease_id,
            closed.lease_revision,
            "updated",
        ),
        ("task.worker_lost", "task", task_id, revision, "updated"),
        (
            "recovery.changed",
            "recovery",
            closed.recovery_id,
            1,
            "created",
        ),
    ]))
}

async fn expire_if_due(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
) -> Result<Option<Vec<FactRow>>, TaskFailure> {
    expire_matching_lease(tx, workspace_id, task_id, None, at).await
}

/// End live leases whose attempt is bound to `session_id` and enqueue recovery.
/// Presence close is a confirmed stop: ownership ends as `revoked`, not a lease deadline.
/// The caller must insert the operation receipt before this writes outbox facts.
pub(crate) async fn recover_closed_session(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    session_id: Uuid,
    at: OffsetDateTime,
    actor_id: Uuid,
    operation_id: Uuid,
) -> Result<(), TaskFailure> {
    let tasks: Vec<Uuid> = sqlx::query_scalar(
        "SELECT a.task_id
         FROM aw.task_attempts a
         JOIN aw.task_leases l
           ON l.workspace_id = a.workspace_id AND l.attempt_id = a.attempt_id
         WHERE a.workspace_id = $1 AND a.session_id = $2
           AND a.ended_at IS NULL AND l.ended_at IS NULL
         ORDER BY a.task_id
         FOR UPDATE OF a, l",
    )
    .bind(workspace_id)
    .bind(session_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for task_id in tasks {
        let Some(facts) = finish_loss(
            tx,
            workspace_id,
            task_id,
            at,
            "revoked",
            "session_closed",
            "session_closed",
            "lease.revoked",
        )
        .await?
        else {
            continue;
        };
        let project_id: Uuid = sqlx::query_scalar(
            "SELECT project_id FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(workspace_id)
        .bind(task_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        outbox::insert_facts(
            tx,
            outbox::OutboxWrite {
                workspace_id,
                project_id: Some(project_id),
                actor_id,
                session_id: Some(session_id),
                operation_id,
                at,
                facts: &outbox_facts(&facts),
            },
        )
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// End live leases owned by `agent_id` and enqueue recovery. Deregistration is a
/// confirmed stop of registry participation, not a lease deadline.
/// The caller must insert the operation receipt before this writes outbox facts.
pub(crate) async fn recover_agent_attempts(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    at: OffsetDateTime,
    actor_id: Uuid,
    operation_id: Uuid,
) -> Result<(), TaskFailure> {
    let tasks: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT a.task_id, a.session_id
         FROM aw.task_attempts a
         JOIN aw.task_leases l
           ON l.workspace_id = a.workspace_id AND l.attempt_id = a.attempt_id
         WHERE a.workspace_id = $1 AND a.owner_principal_id = $2
           AND a.ended_at IS NULL AND l.ended_at IS NULL
         ORDER BY a.task_id
         FOR UPDATE OF a, l",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (task_id, session_id) in tasks {
        let Some(facts) = finish_loss(
            tx,
            workspace_id,
            task_id,
            at,
            "revoked",
            "agent_deregistered",
            "agent_deregistered",
            "lease.revoked",
        )
        .await?
        else {
            continue;
        };
        let project_id: Uuid = sqlx::query_scalar(
            "SELECT project_id FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(workspace_id)
        .bind(task_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        outbox::insert_facts(
            tx,
            outbox::OutboxWrite {
                workspace_id,
                project_id: Some(project_id),
                actor_id,
                session_id,
                operation_id,
                at,
                facts: &outbox_facts(&facts),
            },
        )
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

async fn expire_matching_lease(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    expected_lease: Option<Uuid>,
    at: OffsetDateTime,
) -> Result<Option<Vec<FactRow>>, TaskFailure> {
    let Some(lease) = live_lease(tx, workspace_id, task_id).await? else {
        return Ok(None);
    };
    if expected_lease.is_some_and(|id| id != lease.lease_id) || lease.expires_at > at {
        return Ok(None);
    }
    finish_loss(
        tx,
        workspace_id,
        task_id,
        at,
        "expired",
        "deadline",
        "lease_expired",
        "lease.expired",
    )
    .await
}

fn validate_policy(policy: &ReviewPolicy) -> Result<(), TaskFailure> {
    if policy.allowed_reviewer_kinds.len() > 3 || policy.required_check_ids.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    for kind in &policy.allowed_reviewer_kinds {
        if !matches!(kind.as_str(), "human" | "agent" | "ci") {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    for check in &policy.required_check_ids {
        task::capability_id(check).map_err(|_| TaskFailure::InvalidRequest)?;
    }
    Ok(())
}

fn policy_json(policy: Option<&ReviewPolicy>) -> Value {
    match policy {
        Some(policy) => json!({
            "require_review": policy.require_review,
            "allowed_reviewer_kinds": policy.allowed_reviewer_kinds,
            "required_check_ids": policy.required_check_ids,
            "critical": policy.critical,
        }),
        None => json!({
            "require_review": false,
            "allowed_reviewer_kinds": [],
            "required_check_ids": [],
            "critical": false,
        }),
    }
}

pub(crate) async fn begin(
    pool: &PgPool,
    proof: &Proof,
    workspace_id: Uuid,
    write: bool,
) -> Result<(Transaction<'static, Postgres>, Access, OffsetDateTime, i64), TaskFailure> {
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let digest = proof_digest(proof)?;
    if proof.class == ProofClass::WebSession {
        lock_browser_authority(&mut tx, &digest, write).await?;
    }
    lock_clock(&mut tx, workspace_id, write).await?;
    let at = decision_time(&mut tx).await?;
    let mut access = load_access(&mut tx, proof.class, &digest, workspace_id, at, write).await?;
    access.request_id = proof.request_id.map(Uuid::from_bytes);
    let epoch = authz_epoch(&mut tx, workspace_id).await?;
    Ok((tx, access, at, epoch))
}

/// Lock and check the browser session behind a command that belongs to no workspace.
/// A write holds the account alone, so what one account creates is decided in turn,
/// whichever of its sessions asks.
pub(crate) async fn begin_account(
    pool: &PgPool,
    proof: &Proof,
    write: bool,
) -> Result<(Transaction<'static, Postgres>, Uuid, OffsetDateTime), TaskFailure> {
    if proof.class != ProofClass::WebSession {
        return Err(TaskFailure::PermissionDenied);
    }
    let digest = proof_digest(proof)?;
    let mut tx = pool.begin().await.map_err(unavailable)?;
    if write {
        // Before the shared lock below, which two sessions could not both upgrade.
        sqlx::query(
            "SELECT user_id FROM aw.human_users WHERE user_id =
                (SELECT user_id FROM aw.web_sessions WHERE secret_hash = $1)
             FOR NO KEY UPDATE",
        )
        .bind(digest.as_storage_bytes().as_slice())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    let (account, deadline) = lock_browser_authority(&mut tx, &digest, write).await?;
    let at = decision_time(&mut tx).await?;
    if deadline <= at {
        return Err(TaskFailure::InvalidCredential);
    }
    Ok((tx, account, at))
}

/// Check, under its clock, that the session behind `begin_account` may still read a
/// workspace. Returns the time of the decision and the current workspace revision.
pub(crate) async fn authorize_workspace(
    tx: &mut Transaction<'_, Postgres>,
    proof: &Proof,
    workspace_id: Uuid,
) -> Result<(OffsetDateTime, i64), TaskFailure> {
    let digest = proof_digest(proof)?;
    lock_clock(tx, workspace_id, false).await?;
    let at = decision_time(tx).await?;
    let access = load_access(tx, proof.class, &digest, workspace_id, at, false).await?;
    if !access.allows(Action::WorkspaceRead) {
        return Err(TaskFailure::PermissionDenied);
    }
    let revision: Option<i64> = sqlx::query_scalar(
        "SELECT revision FROM aw.workspaces WHERE workspace_id = $1 AND archived_at IS NULL",
    )
    .bind(workspace_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok((at, revision.ok_or(TaskFailure::NotFound)?))
}

impl TaskStore for TaskAdapter {
    type PageDisclosure = disclosure::Disclosure;

    async fn list_task_page(
        &self,
        command: aw_application::task::ListTaskPage,
    ) -> Result<(String, Self::PageDisclosure), TaskFailure> {
        self.prepare_task_page(command).await
    }

    async fn negotiate(
        &self,
        command: Negotiate,
    ) -> Result<(Vec<CapabilityReport>, String), TaskFailure> {
        if command.capabilities.len() > 100 {
            return Err(TaskFailure::InvalidRequest);
        }
        check_versions(&command.versions)?;
        let workspace_id = uuid_of(command.workspace_id);
        let (tx, access, at, _) = begin(&self.pool, &command.proof, workspace_id, false).await?;
        if !access.allows(Action::WorkspaceRead) {
            return Err(TaskFailure::PermissionDenied);
        }
        let mut reports = Vec::with_capacity(command.capabilities.len());
        for name in command.capabilities {
            let action = match name.as_str() {
                "workspace.read" => Some(Action::WorkspaceRead),
                "tasks.read" => Some(Action::TasksRead),
                "tasks.create" => Some(Action::TasksCreate),
                "tasks.update" => Some(Action::TasksUpdate),
                "tasks.assign" => Some(Action::TasksAssign),
                "tasks.claim" => Some(Action::TasksClaim),
                "tasks.renew" => Some(Action::TasksRenew),
                "tasks.checkpoint" => Some(Action::TasksCheckpoint),
                "tasks.handoff" => Some(Action::TasksHandoff),
                "tasks.result" => Some(Action::TasksResult),
                "recovery.read" => Some(Action::RecoveryRead),
                "events.read" => Some(Action::EventsRead),
                "tasks.pause" => Some(Action::TasksPause),
                "tasks.cancel" => Some(Action::TasksCancel),
                "tasks.archive" => Some(Action::TasksArchive),
                "resources.read" => Some(Action::ResourcesRead),
                "resources.declare" => Some(Action::ResourcesDeclare),
                "resources.override" => Some(Action::ResourcesOverride),
                "operations.read" => Some(Action::OperationsRead),
                "quota.read" => Some(Action::QuotaRead),
                "quota.report" => Some(Action::QuotaReport),
                "quota.manage" => Some(Action::QuotaManage),
                "audit.read" => Some(Action::AuditRead),
                _ => None,
            };
            let report = if let Some(action) = action {
                CapabilityReport {
                    name,
                    status: "available",
                    permitted: access.allows(action),
                    reason: None,
                }
            } else if name.contains("quota") {
                CapabilityReport {
                    name,
                    status: "unknown",
                    permitted: false,
                    reason: Some("OQ-007 evidence is absent"),
                }
            } else {
                CapabilityReport {
                    name,
                    status: "unsupported",
                    permitted: false,
                    reason: Some("not implemented"),
                }
            };
            reports.push(report);
        }
        tx.commit().await.map_err(unavailable)?;
        Ok((reports, format_ts(at)))
    }

    async fn create_task(&self, command: CreateTask) -> Result<TaskOutcome, TaskFailure> {
        task::title(&command.title).map_err(|_| TaskFailure::InvalidRequest)?;
        task::body_text(&command.description).map_err(|_| TaskFailure::InvalidRequest)?;
        task::criteria(&command.acceptance_criteria).map_err(|_| TaskFailure::InvalidRequest)?;
        for capability in &command.required_capabilities {
            task::capability_id(capability).map_err(|_| TaskFailure::InvalidRequest)?;
        }
        if let Some(policy) = &command.review_policy {
            validate_policy(policy)?;
        }
        let workspace_id = uuid_of(command.workspace_id);
        let project_id = uuid_of(command.project_id);
        let operation_id = uuid_of(command.operation_id);
        let canonical = json!({
            "acceptance_criteria": command.acceptance_criteria,
            "description": command.description,
            "priority": command.priority,
            "project_id": project_id.to_string(),
            "required_capabilities": command.required_capabilities,
            "review_policy": policy_json(command.review_policy.as_ref()),
            "title": command.title,
            "unsupported": command.unsupported,
        });
        let digest = fingerprint(OperationKind::CreateTask.as_str(), &canonical)?;
        let (mut tx, access, at, _) = begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(unavailable)?;
            return Ok(prior);
        }
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::TasksCreate,
                at,
            )
            .await?,
        )?;
        if command.unsupported || !command.required_capabilities.is_empty() {
            let failure = TaskFailure::Unprocessable("capability_unavailable");
            let body = failure_body(failure);
            return commit_effect(
                tx,
                &access,
                workspace_id,
                operation_id,
                Effect {
                    kind: OperationKind::CreateTask,
                    fingerprint: &digest,
                    target_id: project_id,
                    project_id,
                    status: failure.status(),
                    body,
                    target_type: "project",
                    succeeded: false,
                    action: "tasks.create",
                    version: 1,
                    session_id: None,
                    facts: Vec::new(),
                },
                at,
            )
            .await;
        }
        let task_id = Uuid::new_v4();
        let policy = policy_json(command.review_policy.as_ref());
        sqlx::query(
            "INSERT INTO aw.tasks (
                workspace_id, task_id, project_id, created_by_principal_id, title, description,
                priority, state, revision, last_lease_generation, task_scope, required_capabilities,
                acceptance_criteria, review_policy, created_at, updated_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,'todo',1,0,'{}'::jsonb,$8,$9,$10,$11,$11)",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(&command.title)
        .bind(&command.description)
        .bind(command.priority)
        .bind(json!({ "items": command.required_capabilities }))
        .bind(json!({ "items": command.acceptance_criteria }))
        .bind(&policy)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
             VALUES ($1, $2, 'task', $3)",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let record = load_task(&mut tx, workspace_id, task_id, false)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::CreateTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id,
                status: 201,
                body,
                target_type: "task",
                succeeded: true,
                action: "tasks.create",
                version: 1,
                session_id: None,
                facts: vec![
                    ("task.changed", "task", task_id, 1, "created"),
                    ("task.ready", "task", task_id, 1, "created"),
                ],
            },
            at,
        )
        .await
    }

    async fn get_task(&self, command: ReadTask) -> Result<TaskOutcome, TaskFailure> {
        read_task_or_context(&self.pool, command, false).await
    }

    async fn get_context(&self, command: ReadTask) -> Result<TaskOutcome, TaskFailure> {
        read_task_or_context(&self.pool, command, true).await
    }

    async fn check_context(&self, command: CheckContext) -> Result<TaskOutcome, TaskFailure> {
        check_task_context(&self.pool, command).await
    }

    async fn claim_task(&self, command: ClaimTask) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let operation_id = uuid_of(command.operation_id);
        let session = command.session_id.map(uuid_of);
        let mut resources: Vec<Value> = command
            .resources
            .iter()
            .map(|item| {
                json!({
                    "access": item.access,
                    "branch": item.branch,
                    "kind": item.kind,
                    "path": item.path,
                    "repository_id": uuid_of(item.repository_id).to_string(),
                    "worktree_id": item.worktree_id.map(|id| uuid_of(id).to_string()),
                })
            })
            .collect();
        resources.sort_by_key(std::string::ToString::to_string);
        let canonical = json!({
            "expected_revision": command.expected_revision,
            "override_id": command.override_id.map(|id| uuid_of(id).to_string()),
            "recovery": command.recovery,
            "resources": resources,
            "session_id": session.map(|id| id.to_string()),
            "task_id": task_id.to_string(),
        });
        let digest = fingerprint(OperationKind::ClaimTask.as_str(), &canonical)?;
        let (mut tx, access, at, _) = begin(&self.pool, &command.proof, workspace_id, true).await?;
        if access.kind == PrincipalKind::Agent {
            let Some(session_id) = session else {
                return Err(TaskFailure::InvalidRequest);
            };
            let Some(token_id) = access.token_id else {
                return Err(TaskFailure::PermissionDenied);
            };
            if !open_session(
                &mut tx,
                workspace_id,
                access.principal_id,
                token_id,
                session_id,
            )
            .await?
            {
                return Err(TaskFailure::InvalidRequest);
            }
        } else if session.is_some() {
            return Err(TaskFailure::InvalidRequest);
        }
        if let Some(prior) =
            replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(unavailable)?;
            return Ok(prior);
        }
        let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
            return Err(TaskFailure::NotFound);
        };
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                workspace_id,
                record.project_id,
                Action::TasksClaim,
                at,
            )
            .await?,
        )?;
        let reject = |tx, failure: TaskFailure, facts| {
            let body = failure_body(failure);
            commit_effect(
                tx,
                &access,
                workspace_id,
                operation_id,
                Effect {
                    kind: OperationKind::ClaimTask,
                    fingerprint: &digest,
                    target_id: task_id,
                    project_id: record.project_id,
                    status: failure.status(),
                    body,
                    target_type: "task",
                    succeeded: false,
                    action: "tasks.claim",
                    version: record.revision,
                    session_id: session,
                    facts,
                },
                at,
            )
        };
        if command.recovery {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::RecoveryBlocked),
                Vec::new(),
            )
            .await;
        }
        if !string_list(&record.capabilities).is_empty() {
            return reject(
                tx,
                TaskFailure::Unprocessable("capability_unavailable"),
                Vec::new(),
            )
            .await;
        }
        if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::RecoveryBlocked),
                facts,
            )
            .await;
        }
        if held(&mut tx, workspace_id, task_id).await? {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::SchedulingHeld),
                Vec::new(),
            )
            .await;
        }
        if record.state == "waiting_dependency"
            || unfinished_predecessors(&mut tx, workspace_id, task_id).await? > 0
        {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::DependencyIncomplete),
                Vec::new(),
            )
            .await;
        }
        if live_lease(&mut tx, workspace_id, task_id).await?.is_some()
            || record.state == "claimed"
            || record.state == "working"
        {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::Claim),
                Vec::new(),
            )
            .await;
        }
        if !matches!(record.state.as_str(), "todo") {
            let failure = if matches!(
                record.state.as_str(),
                "worker_lost" | "available_for_recovery" | "failed"
            ) {
                TaskFailure::Conflict(aw_application::task::TaskConflict::RecoveryBlocked)
            } else {
                TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition)
            };
            return reject(tx, failure, Vec::new()).await;
        }
        if record.revision != command.expected_revision {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
                Vec::new(),
            )
            .await;
        }
        if access.kind == PrincipalKind::Agent
            && let Some(block) = quota::claim_block(
                &mut tx,
                workspace_id,
                access.principal_id,
                record.project_id,
                at,
            )
            .await?
        {
            let blocker_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO aw.task_blockers (
                    workspace_id, blocker_id, task_id, opened_by_principal_id, reason, created_at
                 ) VALUES ($1,$2,$3,$4,$5,$6)",
            )
            .bind(workspace_id)
            .bind(blocker_id)
            .bind(task_id)
            .bind(access.principal_id)
            .bind(&block.reason)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            let failure = TaskFailure::Conflict(aw_application::task::TaskConflict::ClaimQuota);
            let mut body = failure_body(failure);
            body["error"]["details"] = json!({ "reason": block.reason });
            return commit_effect(
                tx,
                &access,
                workspace_id,
                operation_id,
                Effect {
                    kind: OperationKind::ClaimTask,
                    fingerprint: &digest,
                    target_id: task_id,
                    project_id: record.project_id,
                    status: failure.status(),
                    body,
                    target_type: "task",
                    succeeded: false,
                    action: "tasks.claim",
                    version: record.revision,
                    session_id: session,
                    facts: Vec::new(),
                },
                at,
            )
            .await;
        }
        let override_binding = match command.override_id {
            Some(id) => Some(
                resource::load_override(&mut tx, workspace_id, uuid_of(id), task_id, at).await?,
            ),
            None => None,
        };
        let override_lock = override_binding.as_ref().map(|binding| binding.lock_id);
        let raw: Vec<RawDeclaration<'_>> = command
            .resources
            .iter()
            .map(|item| RawDeclaration {
                repository_id: uuid_of(item.repository_id),
                worktree_id: item.worktree_id.map(uuid_of),
                branch: item.branch.as_deref(),
                kind: &item.kind,
                path: &item.path,
                access: &item.access,
            })
            .collect();
        let pending = if raw.is_empty() {
            None
        } else {
            let decided = resource::plan(
                &mut tx,
                workspace_id,
                record.project_id,
                at,
                &raw,
                override_binding.as_ref(),
            )
            .await?;
            if decided.blocked {
                let acquisition = resource::commit(
                    &mut tx,
                    workspace_id,
                    record.project_id,
                    task_id,
                    at,
                    decided,
                    resource::Grant {
                        lease_id: None,
                        expires_at: None,
                        override_lock,
                    },
                )
                .await?;
                let failure = TaskFailure::Conflict(aw_application::task::TaskConflict::Resource);
                let mut body = failure_body(failure);
                if let Some(conflict) = acquisition
                    .conflicts
                    .iter()
                    .find(|conflict| conflict.blocked_hit)
                    .or_else(|| acquisition.conflicts.first())
                {
                    body["error"]["details"] =
                        json!({ "conflict_id": conflict.conflict_id.to_string() });
                }
                return commit_effect(
                    tx,
                    &access,
                    workspace_id,
                    operation_id,
                    Effect {
                        kind: OperationKind::ClaimTask,
                        fingerprint: &digest,
                        target_id: task_id,
                        project_id: record.project_id,
                        status: failure.status(),
                        body,
                        target_type: "task",
                        succeeded: false,
                        action: "tasks.claim",
                        version: record.revision,
                        session_id: session,
                        facts: Vec::new(),
                    },
                    at,
                )
                .await;
            }
            Some(decided)
        };
        let attempt_id = Uuid::new_v4();
        let lease_id = Uuid::new_v4();
        let generation = record.last_lease_generation.saturating_add(1);
        let expires = at + Duration::seconds(LEASE_SECONDS);
        let (bound_session, bound_token, bound_user, bound_web) = match access.class {
            ProofClass::Bearer => (session, access.token_id, None, None),
            ProofClass::WebSession => (None, None, access.user_id, access.web_session_id),
        };
        sqlx::query(
            "INSERT INTO aw.task_attempts (
                workspace_id, attempt_id, task_id, owner_principal_id, session_id, api_token_id,
                user_id, web_session_id, generation, started_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        )
        .bind(workspace_id)
        .bind(attempt_id)
        .bind(task_id)
        .bind(access.principal_id)
        .bind(bound_session)
        .bind(bound_token)
        .bind(bound_user)
        .bind(bound_web)
        .bind(generation)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO aw.task_leases (
                workspace_id, lease_id, task_id, attempt_id, generation, revision, state, issued_at, expires_at
             ) VALUES ($1,$2,$3,$4,$5,1,'active',$6,$7)",
        )
        .bind(workspace_id)
        .bind(lease_id)
        .bind(task_id)
        .bind(attempt_id)
        .bind(generation)
        .bind(at)
        .bind(expires)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let warnings = if let Some(decided) = pending {
            let acquisition = resource::commit(
                &mut tx,
                workspace_id,
                record.project_id,
                task_id,
                at,
                decided,
                resource::Grant {
                    lease_id: Some(lease_id),
                    expires_at: Some(expires),
                    override_lock,
                },
            )
            .await?;
            if acquisition.blocked {
                return Err(TaskFailure::Unavailable);
            }
            let mut rendered = Vec::with_capacity(acquisition.conflicts.len());
            for conflict in &acquisition.conflicts {
                let visible = if conflict.lock_project_id == record.project_id {
                    true
                } else {
                    apply_gate(
                        gate_project(
                            &mut tx,
                            &access,
                            workspace_id,
                            conflict.lock_project_id,
                            Action::ProjectsRead,
                            at,
                        )
                        .await?,
                    )
                    .is_ok()
                };
                rendered.push(resource::conflict_value(conflict, false, visible));
            }
            rendered
        } else {
            Vec::new()
        };
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.tasks
             SET state = 'claimed', revision = revision + 1, last_lease_generation = $3, updated_at = $4
             WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(generation)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let record = load_task(&mut tx, workspace_id, task_id, false)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let task_body = task_document(&mut tx, workspace_id, task_id, &record).await?;
        let owner = actor_value(&mut tx, workspace_id, access.principal_id, session).await?;
        let agent_id = if access.kind == PrincipalKind::Agent {
            Some(access.principal_id.to_string())
        } else {
            None
        };
        let body = json!({
            "task": task_body,
            "lease": {
                "lease_id": lease_id.to_string(),
                "attempt_id": attempt_id.to_string(),
                "task_id": task_id.to_string(),
                "agent_id": agent_id,
                "session_id": session.map(|id| id.to_string()),
                "generation": generation.to_string(),
                "revision": "1",
                "status": "active",
                "expires_at": format_ts(expires),
                "owner": owner,
            },
            "server_time": format_ts(at),
            "warnings": warnings,
        });
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::ClaimTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: 200,
                body,
                target_type: "task",
                succeeded: true,
                action: "tasks.claim",
                version: revision,
                session_id: session,
                facts: vec![
                    ("task.changed", "task", task_id, revision, "updated"),
                    ("lease.claimed", "lease", lease_id, 1, "created"),
                ],
            },
            at,
        )
        .await
    }

    #[allow(clippy::type_complexity)]
    async fn get_lease(&self, command: ReadLease) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let lease_id = uuid_of(command.lease_id);
        let (mut tx, access, at, _) =
            begin(&self.pool, &command.proof, workspace_id, false).await?;
        let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
            return Err(TaskFailure::NotFound);
        };
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                workspace_id,
                record.project_id,
                Action::TasksRead,
                at,
            )
            .await?,
        )?;
        let row: Option<(Uuid, i64, i64, String, OffsetDateTime, Option<OffsetDateTime>, Uuid, Option<Uuid>)> =
            sqlx::query_as(
                "SELECT l.attempt_id, l.generation, l.revision, l.state, l.expires_at, l.ended_at,
                        a.owner_principal_id, a.session_id
                 FROM aw.task_leases l
                 JOIN aw.task_attempts a ON a.workspace_id = l.workspace_id AND a.attempt_id = l.attempt_id
                 WHERE l.workspace_id = $1 AND l.task_id = $2 AND l.lease_id = $3",
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(lease_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        let Some((attempt_id, generation, revision, state, expires, ended, owner, session)) = row
        else {
            return Err(TaskFailure::NotFound);
        };
        let status = if state == "active" && expires <= at {
            "expired"
        } else {
            state.as_str()
        };
        let owner_row: Option<(String,)> = sqlx::query_as(
            "SELECT kind FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
        )
        .bind(workspace_id)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let agent_id = if owner_row.as_ref().is_some_and(|row| row.0 == "agent") {
            Some(owner.to_string())
        } else {
            None
        };
        let mut body = json!({
            "lease_id": lease_id.to_string(),
            "attempt_id": attempt_id.to_string(),
            "task_id": task_id.to_string(),
            "agent_id": agent_id,
            "session_id": session.map(|id| id.to_string()),
            "generation": generation.to_string(),
            "revision": revision.to_string(),
            "status": status,
            "expires_at": format_ts(expires),
            "ended_at": ended.map(format_ts),
            "owner": actor_value(&mut tx, workspace_id, owner, session).await?,
        });
        if ended.is_none() {
            body.as_object_mut()
                .ok_or(TaskFailure::Unavailable)?
                .remove("ended_at");
        }
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn start_task(&self, command: StartTask) -> Result<TaskOutcome, TaskFailure> {
        fenced_transition(
            &self.pool,
            Fenced {
                proof: command.proof,
                workspace_id: uuid_of(command.workspace_id),
                operation_id: uuid_of(command.operation_id),
                task_id: uuid_of(command.task_id),
                expected_revision: command.expected_revision,
                ownership: command.ownership,
                context_version: command.context_version,
                kind: OperationKind::StartTask,
                action: Action::TasksUpdate,
                audit: "tasks.update",
                next_state: "working",
                summary: None,
            },
        )
        .await
    }

    async fn complete_task(&self, command: CompleteTask) -> Result<TaskOutcome, TaskFailure> {
        finish_task(&self.pool, command).await
    }

    async fn publish_result(&self, command: PublishResult) -> Result<TaskOutcome, TaskFailure> {
        task::body_text(&command.summary).map_err(|_| TaskFailure::InvalidRequest)?;
        if command.unsupported {
            let workspace_id = uuid_of(command.workspace_id);
            let task_id = uuid_of(command.task_id);
            let operation_id = uuid_of(command.operation_id);
            let canonical = publish_canonical(&command);
            let digest = fingerprint(OperationKind::PublishResult.as_str(), &canonical)?;
            let (mut tx, access, at, _) =
                begin(&self.pool, &command.proof, workspace_id, true).await?;
            if let Some(prior) =
                replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
            {
                tx.commit().await.map_err(unavailable)?;
                return Ok(prior);
            }
            let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
                return Err(TaskFailure::NotFound);
            };
            apply_gate(
                gate_project(
                    &mut tx,
                    &access,
                    workspace_id,
                    record.project_id,
                    Action::TasksResult,
                    at,
                )
                .await?,
            )?;
            let failure = TaskFailure::Unprocessable("capability_unavailable");
            let body = failure_body(failure);
            return commit_effect(
                tx,
                &access,
                workspace_id,
                operation_id,
                Effect {
                    kind: OperationKind::PublishResult,
                    fingerprint: &digest,
                    target_id: task_id,
                    project_id: record.project_id,
                    status: failure.status(),
                    body,
                    target_type: "task",
                    succeeded: false,
                    action: "tasks.result",
                    version: record.revision,
                    session_id: None,
                    facts: Vec::new(),
                },
                at,
            )
            .await;
        }
        fenced_transition(
            &self.pool,
            Fenced {
                proof: command.proof,
                workspace_id: uuid_of(command.workspace_id),
                operation_id: uuid_of(command.operation_id),
                task_id: uuid_of(command.task_id),
                expected_revision: command.expected_revision,
                ownership: command.ownership,
                context_version: command.context_version,
                kind: OperationKind::PublishResult,
                action: Action::TasksResult,
                audit: "tasks.result",
                next_state: "working",
                summary: Some(command.summary),
            },
        )
        .await
    }

    async fn get_result(&self, command: ReadResult) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let task_id = uuid_of(command.task_id);
        let result_id = uuid_of(command.result_id);
        let (mut tx, access, at, _) =
            begin(&self.pool, &command.proof, workspace_id, false).await?;
        let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
            return Err(TaskFailure::NotFound);
        };
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                workspace_id,
                record.project_id,
                Action::TasksRead,
                at,
            )
            .await?,
        )?;
        let row: Option<(Uuid, i64, String, Uuid, OffsetDateTime)> = sqlx::query_as(
            "SELECT attempt_id, version, summary, published_by_principal_id, published_at
             FROM aw.task_results
             WHERE workspace_id = $1 AND task_id = $2 AND result_id = $3",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(result_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some((attempt_id, version, summary, author, published)) = row else {
            return Err(TaskFailure::NotFound);
        };
        let body = result_document(
            result_id,
            task_id,
            attempt_id,
            version,
            summary,
            actor_value(&mut tx, workspace_id, author, None).await?,
            published,
        );
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    #[allow(clippy::type_complexity)]
    async fn get_operation(&self, command: ReadOperation) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let (mut tx, access, at, _) =
            begin(&self.pool, &command.proof, workspace_id, false).await?;
        if !access.allows(Action::OperationsRead) {
            return Err(TaskFailure::PermissionDenied);
        }
        let row: Option<(
            String,
            String,
            Option<i32>,
            Option<Value>,
            Option<OffsetDateTime>,
            OffsetDateTime,
            Option<String>,
            Option<Uuid>,
        )> = sqlx::query_as(
            "SELECT operation_kind, outcome, response_status, response_body, compacted_at,
                        completed_at, target_type, target_id
                 FROM aw.operations
                 WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3",
        )
        .bind(workspace_id)
        .bind(access.principal_id)
        .bind(operation_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some((kind, outcome, _status, body, compacted, completed, target_type, target_id)) =
            row
        else {
            return Err(TaskFailure::NotFound);
        };
        if compacted.is_some() || body.is_none() {
            return Err(TaskFailure::Gone("idempotency_expired"));
        }
        let mut document = json!({
            "operation_id": operation_id.to_string(),
            "operation_type": kind,
            "status": if outcome == "succeeded" { "committed" } else { "rejected" },
            "created_at": format_ts(completed),
        });
        if outcome != "succeeded"
            && let Some(code) = body
                .as_ref()
                .and_then(|value| value.pointer("/error/code"))
                .and_then(Value::as_str)
        {
            document["outcome_code"] = json!(code);
        }
        if let (Some(target_type), Some(target_id)) = (target_type, target_id)
            && target_type == "task"
        {
            let Some(record) = load_task(&mut tx, workspace_id, target_id, false).await? else {
                return Err(TaskFailure::NotFound);
            };
            apply_gate(
                gate_project(
                    &mut tx,
                    &access,
                    workspace_id,
                    record.project_id,
                    Action::TasksRead,
                    at,
                )
                .await?,
            )?;
            document["target"] = json!({
                "kind": "task",
                "id": target_id.to_string(),
                "project_id": record.project_id.to_string(),
                "revision": record.revision.to_string(),
            });
        }
        let body_json = serde_json::to_string(&document).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn replace_dependencies(
        &self,
        command: ReplaceDependencies,
    ) -> Result<TaskOutcome, TaskFailure> {
        replace_dependencies(&self.pool, command).await
    }

    async fn list_ready(&self, command: ListReady) -> Result<TaskOutcome, TaskFailure> {
        list_ready(&self.pool, command).await
    }

    async fn assign_task(&self, command: AssignTask) -> Result<TaskOutcome, TaskFailure> {
        assign_task(&self.pool, command).await
    }

    async fn hold_task(&self, command: HoldTask) -> Result<TaskOutcome, TaskFailure> {
        hold_task(&self.pool, command).await
    }

    async fn resume_task(&self, command: ResumeTask) -> Result<TaskOutcome, TaskFailure> {
        resume_task(&self.pool, command).await
    }

    async fn list_conflicts(&self, command: ListConflicts) -> Result<TaskOutcome, TaskFailure> {
        list_conflicts(&self.pool, command).await
    }

    async fn list_task_locks(&self, command: ListTaskLocks) -> Result<TaskOutcome, TaskFailure> {
        list_task_locks(&self.pool, command).await
    }

    async fn acquire_task_locks(
        &self,
        command: AcquireTaskLocks,
    ) -> Result<TaskOutcome, TaskFailure> {
        acquire_task_locks(&self.pool, command).await
    }

    async fn release_lock(&self, command: ReleaseLock) -> Result<TaskOutcome, TaskFailure> {
        release_lock(&self.pool, command).await
    }

    async fn override_conflict(
        &self,
        command: OverrideConflict,
    ) -> Result<TaskOutcome, TaskFailure> {
        override_conflict(&self.pool, command).await
    }

    async fn renew_lease(&self, command: RenewLease) -> Result<TaskOutcome, TaskFailure> {
        renew_lease(&self.pool, command).await
    }

    async fn save_checkpoint(&self, command: SaveCheckpoint) -> Result<TaskOutcome, TaskFailure> {
        save_checkpoint(&self.pool, command).await
    }

    async fn release_lease(&self, command: ReleaseLease) -> Result<TaskOutcome, TaskFailure> {
        release_lease(&self.pool, command).await
    }

    async fn handoff_task(&self, command: HandoffTask) -> Result<TaskOutcome, TaskFailure> {
        handoff_task(&self.pool, command).await
    }

    async fn block_task(&self, command: BlockTask) -> Result<TaskOutcome, TaskFailure> {
        lifecycle::block_task(&self.pool, command).await
    }

    async fn unblock_task(&self, command: UnblockTask) -> Result<TaskOutcome, TaskFailure> {
        lifecycle::unblock_task(&self.pool, command).await
    }

    async fn fail_task(&self, command: FailTask) -> Result<TaskOutcome, TaskFailure> {
        lifecycle::fail_task(&self.pool, command).await
    }

    async fn cancel_task(&self, command: TaskDecision) -> Result<TaskOutcome, TaskFailure> {
        decision::cancel_task(&self.pool, command).await
    }

    async fn update_task(&self, command: UpdateTask) -> Result<TaskOutcome, TaskFailure> {
        decision::update_task(&self.pool, command).await
    }

    async fn retry_task(&self, command: RetryTask) -> Result<TaskOutcome, TaskFailure> {
        decision::retry_task(&self.pool, command).await
    }

    async fn reopen_task(&self, command: TaskDecision) -> Result<TaskOutcome, TaskFailure> {
        decision::reopen_task(&self.pool, command).await
    }

    async fn archive_task(&self, command: TaskDecision) -> Result<TaskOutcome, TaskFailure> {
        decision::archive_task(&self.pool, command).await
    }

    async fn get_recovery(&self, command: ReadRecovery) -> Result<TaskOutcome, TaskFailure> {
        get_recovery(&self.pool, command).await
    }

    async fn propose_salvage(&self, command: ProposeSalvage) -> Result<TaskOutcome, TaskFailure> {
        salvage::propose_salvage(&self.pool, command).await
    }

    async fn decide_salvage(&self, command: DecideSalvage) -> Result<TaskOutcome, TaskFailure> {
        salvage::decide_salvage(&self.pool, self.artifact_root.as_deref(), command).await
    }

    async fn event_snapshot(&self, command: EventSnapshot) -> Result<TaskOutcome, TaskFailure> {
        event_snapshot(&self.pool, command).await
    }

    async fn poll_events(&self, command: EventPoll) -> Result<TaskOutcome, TaskFailure> {
        poll_events(&self.pool, command).await
    }

    async fn subscribe(&self, command: Subscribe) -> Result<TaskOutcome, TaskFailure> {
        pages::subscribe(&self.pool, command).await
    }

    async fn unsubscribe(&self, command: Unsubscribe) -> Result<TaskOutcome, TaskFailure> {
        pages::unsubscribe(&self.pool, command).await
    }

    async fn mark_inbox(&self, command: MarkInbox) -> Result<TaskOutcome, TaskFailure> {
        pages::mark_inbox(&self.pool, command).await
    }

    async fn send_message(&self, command: SendMessage) -> Result<TaskOutcome, TaskFailure> {
        pages::send_message(&self.pool, command).await
    }
}

async fn finish_task(pool: &PgPool, command: CompleteTask) -> Result<TaskOutcome, TaskFailure> {
    if command.context_version.len() < 16 {
        return Err(TaskFailure::InvalidRequest);
    }
    if let Some(reason) = &command.reason
        && reason_text(reason).is_err()
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let result_id = uuid_of(command.result_id);
    let operation_id = uuid_of(command.operation_id);
    let digest = fingerprint(
        OperationKind::CompleteTask.as_str(),
        &json!({
            "context_version": command.context_version,
            "expected_revision": command.expected_revision,
            "reason": command.reason,
            "result_id": result_id.to_string(),
            "task_id": task_id.to_string(),
        }),
    )?;
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksApprove,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure| {
        let body = failure_body(failure);
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::CompleteTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body,
                target_type: "task",
                succeeded: false,
                action: "tasks.approve",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if held(&mut tx, workspace_id, task_id).await? {
        return reject(tx, TaskFailure::Conflict(TaskConflict::SchedulingHeld)).await;
    }
    if record.revision != command.expected_revision {
        return reject(tx, TaskFailure::Conflict(TaskConflict::Revision)).await;
    }
    if record.current_result_id != Some(result_id) {
        return reject(tx, TaskFailure::Unprocessable("invalid_reference")).await;
    }
    let knowledge = crate::knowledge::knowledge_context(
        &mut tx,
        &access,
        workspace_id,
        task_id,
        record.project_id,
        at,
    )
    .await?;
    let current = context_version(task_id, record.revision, epoch, &knowledge.material);
    if current != command.context_version {
        return reject(tx, TaskFailure::Conflict(TaskConflict::ContextStale)).await;
    }
    let policy = aw_domain::review::PolicyGate {
        require_review: record
            .review_policy
            .get("require_review")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allowed: string_list_named(&record.review_policy, "allowed_reviewer_kinds"),
        checks: string_list_named(&record.review_policy, "required_check_ids"),
        critical: record
            .review_policy
            .get("critical")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        architecture: record
            .review_policy
            .get("architecture")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let evidence_rows = sqlx::query(
        "SELECT r.result_id, r.review_kind, r.verdict, e.check_name, e.status
         FROM aw.reviews r
         LEFT JOIN aw.review_evidence e
           ON e.workspace_id = r.workspace_id AND e.review_id = r.review_id
         WHERE r.workspace_id = $1 AND r.task_id = $2 AND r.state = 'completed'",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut verdicts: Vec<aw_domain::review::StoredVerdict> = Vec::new();
    for row in evidence_rows {
        let result: Uuid = row.try_get(0).map_err(unavailable)?;
        let kind = row.try_get::<String, _>(1).map_err(unavailable)?;
        let verdict = row.try_get::<String, _>(2).map_err(unavailable)?;
        let check: Option<String> = row.try_get(3).map_err(unavailable)?;
        let status: Option<String> = row.try_get(4).map_err(unavailable)?;
        let Some(kind) = aw_domain::review::ReviewerKind::parse(&kind) else {
            continue;
        };
        let approved = verdict == "approved";
        if let Some(found) = verdicts.iter_mut().find(|item| {
            item.result == *result.as_bytes() && item.kind == kind && item.approved == approved
        }) {
            if status.as_deref() == Some("verified")
                && let Some(check) = check
            {
                found.verified_checks.push(check);
            }
            continue;
        }
        let mut verified_checks = Vec::new();
        if status.as_deref() == Some("verified")
            && let Some(check) = check
        {
            verified_checks.push(check);
        }
        verdicts.push(aw_domain::review::StoredVerdict {
            result: *result.as_bytes(),
            kind,
            approved,
            verified_checks,
        });
    }
    if aw_domain::review::blocks_completion(&policy, *result_id.as_bytes(), &verdicts) {
        return reject(tx, TaskFailure::Conflict(TaskConflict::ReviewRequired)).await;
    }
    let direct_working = record.state == "working" && !policy.review_exit_required();
    if record.state != "review" && !direct_working {
        return reject(tx, TaskFailure::Conflict(TaskConflict::InvalidTransition)).await;
    }
    if let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? {
        if let Some(ownership) = &command.ownership
            && (lease.lease_id.as_bytes() != ownership.lease_id.as_slice()
                || lease.attempt_id.as_bytes() != ownership.attempt_id.as_slice()
                || lease.generation != ownership.generation
                || !binding_matches(&access, &lease))
        {
            return reject(tx, TaskFailure::Conflict(TaskConflict::StaleFence)).await;
        }
        if direct_working && !binding_matches(&access, &lease) {
            return reject(tx, TaskFailure::Conflict(TaskConflict::StaleFence)).await;
        }
        sqlx::query(
            "UPDATE aw.resource_locks SET released_at = $3
             WHERE workspace_id = $1 AND lease_id = $2 AND released_at IS NULL",
        )
        .bind(workspace_id)
        .bind(lease.lease_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE aw.task_leases
             SET state = 'released', ended_at = $3, end_reason = 'completed'
             WHERE workspace_id = $1 AND lease_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(lease.lease_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE aw.task_attempts SET ended_at = $3, end_reason = 'completed'
             WHERE workspace_id = $1 AND attempt_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(lease.attempt_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    } else if direct_working {
        return reject(tx, TaskFailure::Conflict(TaskConflict::StaleFence)).await;
    }
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.tasks SET state = 'done', revision = revision + 1, updated_at = $3
         WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::CompleteTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.approve",
            version: revision,
            session_id: None,
            facts: vec![("task.completed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

fn string_list_named(value: &Value, key: &str) -> Vec<String> {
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
}

async fn read_task_or_context(
    pool: &PgPool,
    command: ReadTask,
    context: bool,
) -> Result<TaskOutcome, TaskFailure> {
    if command.cursor.is_some() {
        return Err(TaskFailure::Cursor);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksRead,
            at,
        )
        .await?,
    )?;
    let body = if context {
        context_document(&mut tx, &access, workspace_id, task_id, &record, at, epoch).await?
    } else {
        task_document(&mut tx, workspace_id, task_id, &record).await?
    };
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

async fn context_document(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    task_id: Uuid,
    record: &TaskRecord,
    at: OffsetDateTime,
    epoch: i64,
) -> Result<Value, TaskFailure> {
    let knowledge = crate::knowledge::knowledge_context(
        tx,
        access,
        workspace_id,
        task_id,
        record.project_id,
        at,
    )
    .await?;
    let mut items = vec![json!({
        "ref": {
            "kind": "task",
            "id": task_id.to_string(),
            "project_id": record.project_id.to_string(),
            "revision": record.revision.to_string()
        },
        "current": true,
        "required": false,
        "title": record.title,
        "text": record.description
    })];
    items.extend(knowledge.items);
    Ok(json!({
        "task_id": task_id.to_string(),
        "task_revision": record.revision.to_string(),
        "context_version": context_version(task_id, record.revision, epoch, &knowledge.material),
        "complete": knowledge.missing.is_empty(),
        "items": items,
        "missing_required": knowledge.missing,
        "next_cursor": Value::Null,
        "generated_at": format_ts(at),
    }))
}

async fn check_task_context(
    pool: &PgPool,
    command: CheckContext,
) -> Result<TaskOutcome, TaskFailure> {
    if command.task_revision < 1 || command.context_version.len() < 16 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksRead,
            at,
        )
        .await?,
    )?;
    let body =
        context_document(&mut tx, &access, workspace_id, task_id, &record, at, epoch).await?;
    if record.revision != command.task_revision {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::Revision,
        ));
    }
    let current = body
        .get("context_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    if current != command.context_version {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::ContextStale,
        ));
    }
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

struct Fenced {
    proof: Proof,
    workspace_id: Uuid,
    operation_id: Uuid,
    task_id: Uuid,
    expected_revision: i64,
    ownership: aw_domain::ownership::Ownership,
    context_version: String,
    kind: OperationKind,
    action: Action,
    audit: &'static str,
    next_state: &'static str,
    summary: Option<String>,
}

fn publish_canonical(command: &PublishResult) -> Value {
    json!({
        "context_version": command.context_version,
        "expected_revision": command.expected_revision,
        "generation": command.ownership.generation,
        "summary": command.summary,
        "task_id": uuid_of(command.task_id).to_string(),
        "unsupported": command.unsupported,
    })
}

async fn fenced_transition(pool: &PgPool, command: Fenced) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1 || command.context_version.len() < 16 {
        return Err(TaskFailure::InvalidRequest);
    }
    let canonical = json!({
        "context_version": command.context_version,
        "expected_revision": command.expected_revision,
        "generation": command.ownership.generation,
        "lease_id": uuid_of(command.ownership.lease_id).to_string(),
        "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
        "summary": command.summary,
        "task_id": command.task_id.to_string(),
    });
    let digest = fingerprint(command.kind.as_str(), &canonical)?;
    let (mut tx, access, at, epoch) =
        begin(pool, &command.proof, command.workspace_id, true).await?;
    if let Some(prior) = replay(
        &mut tx,
        &access,
        command.workspace_id,
        command.operation_id,
        &digest,
        at,
    )
    .await?
    {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, command.workspace_id, command.task_id, true).await?
    else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            command.workspace_id,
            record.project_id,
            command.action,
            at,
        )
        .await?,
    )?;
    if let Some(facts) = expire_if_due(&mut tx, command.workspace_id, command.task_id, at).await? {
        let failure = TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence);
        let body = failure_body(failure);
        return commit_effect(
            tx,
            &access,
            command.workspace_id,
            command.operation_id,
            Effect {
                kind: command.kind,
                fingerprint: &digest,
                target_id: command.task_id,
                project_id: record.project_id,
                status: failure.status(),
                body,
                target_type: "task",
                succeeded: false,
                action: command.audit,
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
        .await;
    }
    let reject = |tx, failure: TaskFailure| {
        let body = failure_body(failure);
        commit_effect(
            tx,
            &access,
            command.workspace_id,
            command.operation_id,
            Effect {
                kind: command.kind,
                fingerprint: &digest,
                target_id: command.task_id,
                project_id: record.project_id,
                status: failure.status(),
                body,
                target_type: "task",
                succeeded: false,
                action: command.audit,
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    let Some(lease) = live_lease(&mut tx, command.workspace_id, command.task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
        )
        .await;
    };
    let attempt_id = uuid_of(command.ownership.attempt_id);
    let lease_id = uuid_of(command.ownership.lease_id);
    if lease.attempt_id != attempt_id
        || lease.lease_id != lease_id
        || lease.generation != command.ownership.generation
        || !binding_matches(&access, &lease)
    {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
        )
        .await;
    }
    if access.kind == PrincipalKind::Agent {
        let Some(session_id) = lease.session_id else {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            )
            .await;
        };
        let Some(token_id) = access.token_id else {
            return Err(TaskFailure::PermissionDenied);
        };
        if !open_session(
            &mut tx,
            command.workspace_id,
            access.principal_id,
            token_id,
            session_id,
        )
        .await?
        {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            )
            .await;
        }
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    let knowledge = crate::knowledge::knowledge_context(
        &mut tx,
        &access,
        command.workspace_id,
        command.task_id,
        record.project_id,
        at,
    )
    .await?;
    let current = context_version(command.task_id, record.revision, epoch, &knowledge.material);
    if command.context_version != current {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::ContextStale),
        )
        .await;
    }
    if held(&mut tx, command.workspace_id, command.task_id).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::SchedulingHeld),
        )
        .await;
    }
    if command.summary.is_none()
        && unfinished_predecessors(&mut tx, command.workspace_id, command.task_id).await? > 0
    {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::DependencyIncomplete),
        )
        .await;
    }
    let publishing = command.summary.is_some();
    if publishing {
        if !matches!(record.state.as_str(), "working" | "review") {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
            )
            .await;
        }
    } else if record.state != "claimed" {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    let (body, version, facts) = if let Some(summary) = command.summary {
        let version_no: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM aw.task_results
             WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(command.workspace_id)
        .bind(command.task_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let result_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.task_results (
                workspace_id, result_id, task_id, attempt_id, version, published_by_principal_id,
                summary, published_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(command.workspace_id)
        .bind(result_id)
        .bind(command.task_id)
        .bind(attempt_id)
        .bind(version_no)
        .bind(access.principal_id)
        .bind(summary.clone())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.tasks SET current_result_id = $3, revision = revision + 1, updated_at = $4
             WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
        )
        .bind(command.workspace_id)
        .bind(command.task_id)
        .bind(result_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let body = json!({
            "result_id": result_id.to_string(),
            "task_id": command.task_id.to_string(),
            "attempt_id": attempt_id.to_string(),
            "revision": version_no.to_string(),
            "summary": summary,
            "author": actor_value(&mut tx, command.workspace_id, access.principal_id, lease.session_id).await?,
            "created_at": format_ts(at),
        });
        let facts = vec![
            (
                "result.published",
                "result",
                result_id,
                version_no,
                "created",
            ),
            ("task.changed", "task", command.task_id, revision, "updated"),
        ];
        (body, revision, facts)
    } else {
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.tasks SET state = $3, revision = revision + 1, updated_at = $4
             WHERE workspace_id = $1 AND task_id = $2 RETURNING revision",
        )
        .bind(command.workspace_id)
        .bind(command.task_id)
        .bind(command.next_state)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let record = load_task(&mut tx, command.workspace_id, command.task_id, false)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let body = task_document(&mut tx, command.workspace_id, command.task_id, &record).await?;
        (
            body,
            revision,
            vec![("task.changed", "task", command.task_id, revision, "updated")],
        )
    };
    commit_effect(
        tx,
        &access,
        command.workspace_id,
        command.operation_id,
        Effect {
            kind: command.kind,
            fingerprint: &digest,
            target_id: command.task_id,
            project_id: record.project_id,
            status: if publishing { 201 } else { 200 },
            body,
            target_type: "task",
            succeeded: true,
            action: command.audit,
            version,
            session_id: lease.session_id,
            facts,
        },
        at,
    )
    .await
}

fn reason_text(value: &str) -> Result<&str, TaskFailure> {
    if value.trim().is_empty() || value.chars().count() > 1000 || value.contains('\0') {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(value)
    }
}

fn terminal_state(state: &str) -> bool {
    matches!(state, "done" | "cancelled" | "failed")
}

async fn task_is_archived(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<bool, TaskFailure> {
    sqlx::query_scalar(
        "SELECT archived_at IS NOT NULL FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn save_revision(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    state: Option<&str>,
    recovery_id: Option<Uuid>,
) -> Result<i64, TaskFailure> {
    sqlx::query_scalar(
        "UPDATE aw.tasks
         SET revision = revision + 1, updated_at = $3, state = COALESCE($4, state),
             current_recovery_id = COALESCE($5, current_recovery_id)
         WHERE workspace_id = $1 AND task_id = $2
         RETURNING revision",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .bind(state)
    .bind(recovery_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn end_owned_lease(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    at: OffsetDateTime,
    reason: &str,
) -> Result<Option<Uuid>, TaskFailure> {
    Ok(close_lease(
        tx,
        workspace_id,
        task_id,
        at,
        "released",
        reason,
        "released",
    )
    .await?
    .map(|closed| closed.recovery_id))
}

async fn replace_dependencies(
    pool: &PgPool,
    command: ReplaceDependencies,
) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1 || command.predecessors.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let mut predecessors: Vec<Uuid> = command.predecessors.iter().copied().map(uuid_of).collect();
    predecessors.sort();
    if predecessors.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(TaskFailure::InvalidRequest);
    }
    let canonical = json!({
        "expected_revision": command.expected_revision,
        "predecessors": predecessors.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::ReplaceDependencies.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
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
    if task_is_archived(&mut tx, workspace_id, task_id).await? {
        return Err(TaskFailure::NotFound);
    }
    let reject = |tx, failure: TaskFailure| {
        let body = failure_body(failure);
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::ReplaceDependencies,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body,
                target_type: "task",
                succeeded: false,
                action: "tasks.update",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if predecessors.contains(&task_id) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::DependencyCycle),
        )
        .await;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if terminal_state(&record.state) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    let mut unfinished = 0i64;
    for predecessor in &predecessors {
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT project_id, state FROM aw.tasks
             WHERE workspace_id = $1 AND task_id = $2 FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(predecessor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some((project_id, state)) = row else {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        };
        if project_id != record.project_id {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        if state != "done" {
            unfinished += 1;
        }
    }
    let edges: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT task_id, predecessor_task_id FROM aw.task_dependencies
         WHERE workspace_id = $1 AND task_id <> $2",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let edge_bytes: Vec<([u8; 16], [u8; 16])> = edges
        .iter()
        .map(|(dependent, predecessor)| (*dependent.as_bytes(), *predecessor.as_bytes()))
        .collect();
    let predecessor_bytes: Vec<[u8; 16]> = predecessors.iter().map(|id| *id.as_bytes()).collect();
    if graph::replacement_cycles(*task_id.as_bytes(), &predecessor_bytes, &edge_bytes) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::DependencyCycle),
        )
        .await;
    }
    let recovery_id =
        if matches!(record.state.as_str(), "claimed" | "working" | "blocked") && unfinished > 0 {
            end_owned_lease(&mut tx, workspace_id, task_id, at, "dependency_invalid").await?
        } else {
            None
        };
    let next_state = if recovery_id.is_some() {
        "worker_lost"
    } else if matches!(record.state.as_str(), "todo" | "waiting_dependency") {
        if unfinished > 0 {
            "waiting_dependency"
        } else {
            "todo"
        }
    } else {
        record.state.as_str()
    };
    sqlx::query("DELETE FROM aw.task_dependencies WHERE workspace_id = $1 AND task_id = $2")
        .bind(workspace_id)
        .bind(task_id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    for predecessor in &predecessors {
        sqlx::query(
            "INSERT INTO aw.task_dependencies (
                workspace_id, task_id, predecessor_task_id, added_by_principal_id, created_at
             ) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(predecessor)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    let revision = save_revision(
        &mut tx,
        workspace_id,
        task_id,
        at,
        Some(next_state),
        recovery_id,
    )
    .await?;
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::ReplaceDependencies,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.update",
            version: revision,
            session_id: None,
            facts: vec![("task.changed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

struct ReadyCursor {
    epoch: i64,
    priority: i32,
    micros: i64,
    task_id: Uuid,
}

fn parse_ready_cursor(raw: &str) -> Result<ReadyCursor, TaskFailure> {
    if !(16..=2048).contains(&raw.len())
        || raw
            .chars()
            .any(|char| !char.is_ascii_alphanumeric() && !matches!(char, '.' | '_' | '~' | '-'))
    {
        return Err(TaskFailure::Cursor);
    }
    let Some(rest) = raw.strip_prefix("rdy.") else {
        return Err(TaskFailure::Cursor);
    };
    let mut parts = rest.splitn(4, '.');
    let epoch = parts
        .next()
        .ok_or(TaskFailure::Cursor)?
        .parse()
        .map_err(|_| TaskFailure::Cursor)?;
    let priority = parts
        .next()
        .ok_or(TaskFailure::Cursor)?
        .parse()
        .map_err(|_| TaskFailure::Cursor)?;
    let micros = parts
        .next()
        .ok_or(TaskFailure::Cursor)?
        .parse()
        .map_err(|_| TaskFailure::Cursor)?;
    let task_id = Uuid::parse_str(parts.next().ok_or(TaskFailure::Cursor)?)
        .map_err(|_| TaskFailure::Cursor)?;
    Ok(ReadyCursor {
        epoch,
        priority,
        micros,
        task_id,
    })
}

fn timestamp_micros(value: OffsetDateTime) -> i64 {
    i64::try_from(value.unix_timestamp_nanos() / 1_000).unwrap_or(i64::MAX)
}

async fn list_ready(pool: &PgPool, command: ListReady) -> Result<TaskOutcome, TaskFailure> {
    if !(1..=200).contains(&command.limit) {
        return Err(TaskFailure::InvalidRequest);
    }
    let cursor = command
        .cursor
        .as_deref()
        .map(parse_ready_cursor)
        .transpose()?;
    let workspace_id = uuid_of(command.workspace_id);
    let project_filter = command.project_id.map(uuid_of);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    if !access.allows(Action::TasksRead) {
        return Err(TaskFailure::PermissionDenied);
    }
    if let Some(cursor) = &cursor
        && cursor.epoch != epoch
    {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::ScopeChanged,
        ));
    }
    let candidate = if access.kind == PrincipalKind::Agent {
        if command
            .agent_id
            .is_some_and(|id| uuid_of(id) != access.principal_id)
        {
            let body = json!({ "items": [], "next_cursor": Value::Null });
            let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(TaskOutcome {
                status: 200,
                body_json,
                replay: false,
            });
        }
        Some(access.principal_id)
    } else {
        command.agent_id.map(uuid_of)
    };
    if let Some(project_id) = project_filter {
        apply_gate(
            gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::TasksRead,
                at,
            )
            .await?,
        )?;
    }
    let rows: Vec<(Uuid, Uuid, i32, OffsetDateTime, String)> = sqlx::query_as(
        "SELECT task_id, project_id, priority, created_at, state
         FROM aw.tasks
         WHERE workspace_id = $1 AND archived_at IS NULL
           AND state IN ('todo', 'waiting_dependency')
           AND ($2::uuid IS NULL OR project_id = $2)
         ORDER BY priority DESC, created_at ASC, task_id ASC",
    )
    .bind(workspace_id)
    .bind(project_filter)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last_included = None;
    let mut overflow = false;
    for (task_id, project_id, priority, created_at, state) in rows {
        if let Some(cursor) = &cursor {
            let micros = timestamp_micros(created_at);
            let after = priority < cursor.priority
                || (priority == cursor.priority && micros > cursor.micros)
                || (priority == cursor.priority
                    && micros == cursor.micros
                    && task_id > cursor.task_id);
            if !after {
                continue;
            }
        }
        if gate_project(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::TasksRead,
            at,
        )
        .await?
            != Gate::Allowed
        {
            continue;
        }
        if let Some(candidate) = candidate {
            let assignee: Option<Uuid> = sqlx::query_scalar(
                "SELECT assignee_principal_id FROM aw.task_assignments
                 WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
            )
            .bind(workspace_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            if assignee.is_some_and(|id| id != candidate) {
                continue;
            }
        }
        if items.len() == usize::try_from(command.limit).unwrap_or(usize::MAX) {
            overflow = true;
            break;
        }
        let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
            continue;
        };
        let mut reasons = Vec::new();
        if state == "waiting_dependency"
            || unfinished_predecessors(&mut tx, workspace_id, task_id).await? > 0
        {
            reasons.push("dependency_incomplete");
        }
        if held(&mut tx, workspace_id, task_id).await? {
            reasons.push("scheduling_held");
        }
        let task = task_document(&mut tx, workspace_id, task_id, &record).await?;
        items.push(json!({
            "task": task,
            "eligible": reasons.is_empty() && state == "todo",
            "reasons": reasons,
            "warnings": [],
        }));
        last_included = Some((priority, created_at, task_id));
    }
    let next_cursor = if overflow {
        last_included.map(|(priority, created_at, task_id)| {
            json!(format!(
                "rdy.{epoch}.{priority}.{}.{task_id}",
                timestamp_micros(created_at)
            ))
        })
    } else {
        None
    };
    let body = json!({ "items": items, "next_cursor": next_cursor });
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

async fn assign_task(pool: &PgPool, command: AssignTask) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let assignee = command.assignee.map(uuid_of);
    let canonical = json!({
        "assignee_principal_id": assignee.map(|id| id.to_string()),
        "expected_revision": command.expected_revision,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::AssignTask.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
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
    let reject = |tx, failure: TaskFailure| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::AssignTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.assign",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if task_is_archived(&mut tx, workspace_id, task_id).await? {
        return Err(TaskFailure::NotFound);
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if terminal_state(&record.state) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    if held(&mut tx, workspace_id, task_id).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::SchedulingHeld),
        )
        .await;
    }
    if let Some(assignee) = assignee {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.principals
                WHERE workspace_id = $1 AND principal_id = $2 AND disabled_at IS NULL
             )",
        )
        .bind(workspace_id)
        .bind(assignee)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !exists {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
    }
    sqlx::query(
        "UPDATE aw.task_assignments SET ended_at = $3
         WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    if let Some(assignee) = assignee {
        sqlx::query(
            "INSERT INTO aw.task_assignments (
                workspace_id, assignment_id, task_id, assignee_principal_id,
                assigned_by_principal_id, assigned_at
             ) VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(workspace_id)
        .bind(Uuid::new_v4())
        .bind(task_id)
        .bind(assignee)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    let revision = save_revision(&mut tx, workspace_id, task_id, at, None, None).await?;
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::AssignTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.assign",
            version: revision,
            session_id: None,
            facts: vec![("task.changed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

async fn hold_task(pool: &PgPool, command: HoldTask) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1
        || !matches!(
            command.disposition.as_str(),
            "retain" | "release_for_recovery"
        )
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "disposition": command.disposition,
        "expected_revision": command.expected_revision,
        "reason": command.reason,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::HoldTask.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    if !access.allows(Action::TasksPause) {
        return Err(TaskFailure::PermissionDenied);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksPause,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::HoldTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.pause",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if task_is_archived(&mut tx, workspace_id, task_id).await? {
        return Err(TaskFailure::NotFound);
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if terminal_state(&record.state) || held(&mut tx, workspace_id, task_id).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    let mut facts = expire_if_due(&mut tx, workspace_id, task_id, at)
        .await?
        .unwrap_or_default();
    let lease = live_lease(&mut tx, workspace_id, task_id).await?;
    let (retained, renew_until, recovery_id, next_state) =
        if command.disposition == "release_for_recovery" {
            let recovery_id =
                end_owned_lease(&mut tx, workspace_id, task_id, at, "release_for_recovery").await?;
            let next = if recovery_id.is_some() {
                Some("worker_lost")
            } else {
                None
            };
            (None, None, recovery_id, next)
        } else if let Some(lease) = lease.filter(|lease| lease.expires_at > at) {
            (Some(lease.lease_id), Some(lease.expires_at), None, None)
        } else {
            (None, None, None, None)
        };
    sqlx::query(
        "INSERT INTO aw.task_holds (
            workspace_id, hold_id, task_id, placed_by_principal_id, reason, lease_disposition,
            retained_lease_id, renew_until, placed_at
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(workspace_id)
    .bind(Uuid::new_v4())
    .bind(task_id)
    .bind(access.principal_id)
    .bind(&command.reason)
    .bind(&command.disposition)
    .bind(retained)
    .bind(renew_until)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let revision =
        save_revision(&mut tx, workspace_id, task_id, at, next_state, recovery_id).await?;
    facts.push(("task.changed", "task", task_id, revision, "updated"));
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::HoldTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.pause",
            version: revision,
            session_id: None,
            facts,
        },
        at,
    )
    .await
}

async fn resume_task(pool: &PgPool, command: ResumeTask) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "expected_revision": command.expected_revision,
        "reason": command.reason,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::ResumeTask.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksPause,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::ResumeTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.pause",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if !held(&mut tx, workspace_id, task_id).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    sqlx::query(
        "UPDATE aw.task_holds
         SET cleared_at = $3, cleared_by_principal_id = $4
         WHERE workspace_id = $1 AND task_id = $2 AND cleared_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(at)
    .bind(access.principal_id)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let next_state = if matches!(record.state.as_str(), "todo" | "waiting_dependency") {
        if unfinished_predecessors(&mut tx, workspace_id, task_id).await? > 0 {
            Some("waiting_dependency")
        } else {
            Some("todo")
        }
    } else {
        None
    };
    let revision = save_revision(&mut tx, workspace_id, task_id, at, next_state, None).await?;
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::ResumeTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.pause",
            version: revision,
            session_id: None,
            facts: vec![("task.changed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

async fn list_conflicts(pool: &PgPool, command: ListConflicts) -> Result<TaskOutcome, TaskFailure> {
    if !(1..=200).contains(&command.limit) {
        return Err(TaskFailure::InvalidRequest);
    }
    if let Some(cursor) = &command.cursor
        && (cursor.len() < 16
            || cursor.len() > 2048
            || !cursor.starts_with("cfl.")
            || cursor.chars().any(|char| {
                !char.is_ascii_alphanumeric() && !matches!(char, '.' | '_' | '~' | '-')
            }))
    {
        return Err(TaskFailure::Cursor);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    if !access.allows(Action::ResourcesRead) {
        return Err(TaskFailure::PermissionDenied);
    }
    let cursor_conflict = if let Some(cursor) = &command.cursor {
        let mut parts = cursor.strip_prefix("cfl.").unwrap_or("").splitn(3, '.');
        let cursor_epoch: i64 = parts
            .next()
            .unwrap_or("")
            .parse()
            .map_err(|_| TaskFailure::Cursor)?;
        if cursor_epoch != epoch {
            return Err(TaskFailure::Conflict(
                aw_application::task::TaskConflict::ScopeChanged,
            ));
        }
        let _micros: i64 = parts
            .next()
            .ok_or(TaskFailure::Cursor)?
            .parse()
            .map_err(|_| TaskFailure::Cursor)?;
        Some(
            Uuid::parse_str(parts.next().ok_or(TaskFailure::Cursor)?)
                .map_err(|_| TaskFailure::Cursor)?,
        )
    } else {
        None
    };
    type ConflictRow = (
        Uuid,
        String,
        String,
        i64,
        Option<OffsetDateTime>,
        OffsetDateTime,
        Uuid,
        Uuid,
    );
    let rows: Vec<ConflictRow> = sqlx::query_as(
        "SELECT c.conflict_id, c.assessment, c.reason, c.revision, c.resolved_at, c.occurred_at,
                    rc.task_id, rc.project_id
             FROM aw.resource_conflicts c
             JOIN aw.resource_claims rc
               ON rc.workspace_id = c.workspace_id AND rc.resource_claim_id = c.requesting_claim_id
             WHERE c.workspace_id = $1
               AND ($2::uuid IS NULL OR rc.project_id = $2)
               AND ($3::uuid IS NULL OR rc.task_id = $3)
             ORDER BY c.occurred_at ASC, c.conflict_id ASC",
    )
    .bind(workspace_id)
    .bind(command.project_id.map(uuid_of))
    .bind(command.task_id.map(uuid_of))
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    let mut overflow = false;
    let mut passed = cursor_conflict.is_none();
    for (
        conflict_id,
        assessment,
        reason,
        revision,
        resolved_at,
        occurred_at,
        _task_id,
        project_id,
    ) in rows
    {
        if !passed {
            if Some(conflict_id) == cursor_conflict {
                passed = true;
            }
            continue;
        }
        if gate_project(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::ResourcesRead,
            at,
        )
        .await?
            != Gate::Allowed
        {
            continue;
        }
        if items.len() == usize::try_from(command.limit).unwrap_or(usize::MAX) {
            overflow = true;
            break;
        }
        let overridden: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.resource_conflict_overrides
                WHERE workspace_id = $1 AND conflict_id = $2 AND expires_at > $3
             )",
        )
        .bind(workspace_id)
        .bind(conflict_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let state = if overridden {
            "overridden"
        } else if resolved_at.is_some() {
            "resolved"
        } else if assessment == "warn" {
            "warning"
        } else {
            "blocked"
        };
        items.push(json!({
            "conflict_id": conflict_id.to_string(),
            "state": state,
            "reason": reason,
            "revision": revision.to_string(),
            "protection": "advisory",
        }));
        last = Some((occurred_at, conflict_id));
    }
    let next_cursor = if overflow {
        last.map(|(occurred_at, conflict_id)| {
            json!(format!(
                "cfl.{epoch}.{}.{conflict_id}",
                timestamp_micros(occurred_at)
            ))
        })
    } else {
        None
    };
    let body = json!({ "items": items, "next_cursor": next_cursor });
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

fn lock_status(
    released_at: Option<OffsetDateTime>,
    expires_at: OffsetDateTime,
    at: OffsetDateTime,
) -> &'static str {
    if released_at.is_some() {
        "released"
    } else if expires_at <= at {
        "expired"
    } else {
        "active"
    }
}

struct LockView {
    lock_id: Uuid,
    task_id: Uuid,
    lease_id: Uuid,
    claim_revision: i64,
    repository_id: Uuid,
    worktree_id: Option<Uuid>,
    branch: Option<String>,
    kind: String,
    selector: String,
    access_mode: String,
    protection: String,
    expires_at: OffsetDateTime,
    status: &'static str,
}

impl LockView {
    fn document(self) -> Value {
        let mut resource = json!({
            "repository_id": self.repository_id.to_string(),
            "kind": self.kind,
            "path": self.selector,
            "access": self.access_mode,
        });
        if let Some(worktree_id) = self.worktree_id {
            resource["worktree_id"] = json!(worktree_id.to_string());
        }
        if let Some(branch) = self.branch {
            resource["branch"] = json!(branch);
        }
        json!({
            "resource_lock_id": self.lock_id.to_string(),
            "task_id": self.task_id.to_string(),
            "lease_id": self.lease_id.to_string(),
            "revision": self.claim_revision.to_string(),
            "resource": resource,
            "protection": self.protection,
            "expires_at": format_ts(self.expires_at),
            "status": self.status,
        })
    }
}

async fn list_task_locks(
    pool: &PgPool,
    command: ListTaskLocks,
) -> Result<TaskOutcome, TaskFailure> {
    if !(1..=200).contains(&command.limit) {
        return Err(TaskFailure::InvalidRequest);
    }
    if let Some(cursor) = &command.cursor
        && (cursor.len() < 16
            || cursor.len() > 2048
            || !cursor.starts_with("rlk.")
            || cursor.chars().any(|char| {
                !char.is_ascii_alphanumeric() && !matches!(char, '.' | '_' | '~' | '-')
            }))
    {
        return Err(TaskFailure::Cursor);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    if !access.allows(Action::ResourcesRead) {
        return Err(TaskFailure::PermissionDenied);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    if record.archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::ResourcesRead,
            at,
        )
        .await?,
    )?;
    let cursor_lock = if let Some(cursor) = &command.cursor {
        let mut parts = cursor.strip_prefix("rlk.").unwrap_or("").split('.');
        let cursor_epoch: i64 = parts
            .next()
            .unwrap_or("")
            .parse()
            .map_err(|_| TaskFailure::Cursor)?;
        if cursor_epoch != epoch {
            return Err(TaskFailure::Conflict(
                aw_application::task::TaskConflict::ScopeChanged,
            ));
        }
        let lock_id = Uuid::parse_str(parts.next().ok_or(TaskFailure::Cursor)?)
            .map_err(|_| TaskFailure::Cursor)?;
        if parts.next().is_some() {
            return Err(TaskFailure::Cursor);
        }
        Some(lock_id)
    } else {
        None
    };
    type LockRow = (
        Uuid,
        Uuid,
        i64,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        String,
        String,
        String,
        String,
        OffsetDateTime,
        Option<OffsetDateTime>,
    );
    let rows: Vec<LockRow> = sqlx::query_as(
        "SELECT l.resource_lock_id, l.lease_id, c.revision, c.repository_id, c.worktree_id,
                c.canonical_branch, c.resource_kind, c.selector, c.access_mode, l.protection,
                l.expires_at, l.released_at
         FROM aw.resource_locks l
         JOIN aw.resource_claims c
           ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
         WHERE l.workspace_id = $1 AND l.task_id = $2
           AND ($3::uuid IS NULL OR l.resource_lock_id > $3)
           AND c.repository_id IS NOT NULL
         ORDER BY l.resource_lock_id ASC
         LIMIT $4",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(cursor_lock)
    .bind(command.limit + 1)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let overflow = rows.len() > usize::try_from(command.limit).unwrap_or(usize::MAX);
    let mut items = Vec::new();
    let mut last = None;
    for (
        lock_id,
        lease_id,
        claim_revision,
        repository_id,
        worktree_id,
        branch,
        kind,
        selector,
        access_mode,
        protection,
        expires_at,
        released_at,
    ) in rows
        .into_iter()
        .take(usize::try_from(command.limit).unwrap_or(usize::MAX))
    {
        let Some(repository_id) = repository_id else {
            continue;
        };
        items.push(
            LockView {
                lock_id,
                task_id,
                lease_id,
                claim_revision,
                repository_id,
                worktree_id,
                branch,
                kind,
                selector,
                access_mode,
                protection,
                expires_at,
                status: lock_status(released_at, expires_at, at),
            }
            .document(),
        );
        last = Some(lock_id);
    }
    let next_cursor = if overflow {
        last.map(|lock_id| json!(format!("rlk.{epoch}.{lock_id}")))
    } else {
        None
    };
    let body = json!({ "items": items, "next_cursor": next_cursor });
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

async fn acquire_task_locks(
    pool: &PgPool,
    command: AcquireTaskLocks,
) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1
        || command.resources.is_empty()
        || command.resources.len() > 100
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let mut resources: Vec<Value> = command
        .resources
        .iter()
        .map(|item| {
            json!({
                "access": item.access,
                "branch": item.branch,
                "kind": item.kind,
                "path": item.path,
                "repository_id": uuid_of(item.repository_id).to_string(),
                "worktree_id": item.worktree_id.map(|id| uuid_of(id).to_string()),
            })
        })
        .collect();
    resources.sort_by_key(std::string::ToString::to_string);
    let canonical = json!({
        "expected_revision": command.expected_revision,
        "override_id": command.override_id.map(|id| uuid_of(id).to_string()),
        "ownership": {
            "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
            "generation": command.ownership.generation,
            "lease_id": uuid_of(command.ownership.lease_id).to_string(),
        },
        "resources": resources,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::AcquireTaskLocks.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    if record.archived_at.is_some() {
        return Err(TaskFailure::NotFound);
    }
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::ResourcesDeclare,
            at,
        )
        .await?,
    )?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let reject = |tx, failure: TaskFailure, details: Option<Value>, facts| {
        let mut body = failure_body(failure);
        if let Some(details) = details {
            body["error"]["details"] = details;
        }
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::AcquireTaskLocks,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body,
                target_type: "task",
                succeeded: false,
                action: "resources.declare",
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            None,
            facts,
        )
        .await;
    }
    let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            None,
            Vec::new(),
        )
        .await;
    };
    let fence_matches = uuid_of(command.ownership.attempt_id) == lease.attempt_id
        && uuid_of(command.ownership.lease_id) == lease.lease_id
        && command.ownership.generation == lease.generation;
    if !fence_matches
        || !binding_matches(&access, &lease)
        || lease.expires_at <= at
        || lease.state != "active"
    {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            None,
            Vec::new(),
        )
        .await;
    }
    if held(&mut tx, workspace_id, task_id).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::SchedulingHeld),
            None,
            Vec::new(),
        )
        .await;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
            None,
            Vec::new(),
        )
        .await;
    }
    let override_binding = match command.override_id {
        Some(id) => {
            Some(resource::load_override(&mut tx, workspace_id, uuid_of(id), task_id, at).await?)
        }
        None => None,
    };
    let override_lock = override_binding.as_ref().map(|binding| binding.lock_id);
    let raw: Vec<RawDeclaration<'_>> = command
        .resources
        .iter()
        .map(|item| RawDeclaration {
            repository_id: uuid_of(item.repository_id),
            worktree_id: item.worktree_id.map(uuid_of),
            branch: item.branch.as_deref(),
            kind: &item.kind,
            path: &item.path,
            access: &item.access,
        })
        .collect();
    let decided = resource::plan(
        &mut tx,
        workspace_id,
        record.project_id,
        at,
        &raw,
        override_binding.as_ref(),
    )
    .await?;
    if decided.blocked {
        let acquisition = resource::commit(
            &mut tx,
            workspace_id,
            record.project_id,
            task_id,
            at,
            decided,
            resource::Grant {
                lease_id: None,
                expires_at: None,
                override_lock,
            },
        )
        .await?;
        let details = acquisition
            .conflicts
            .iter()
            .find(|conflict| conflict.blocked_hit)
            .or_else(|| acquisition.conflicts.first())
            .map(|conflict| json!({ "conflict_id": conflict.conflict_id.to_string() }));
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Resource),
            details,
            Vec::new(),
        )
        .await;
    }
    let acquisition = resource::commit(
        &mut tx,
        workspace_id,
        record.project_id,
        task_id,
        at,
        decided,
        resource::Grant {
            lease_id: Some(lease.lease_id),
            expires_at: Some(lease.expires_at),
            override_lock,
        },
    )
    .await?;
    if acquisition.blocked {
        return Err(TaskFailure::Unavailable);
    }
    let revision = save_revision(&mut tx, workspace_id, task_id, at, None, None).await?;
    type LockRow = (
        Uuid,
        i64,
        Option<Uuid>,
        Option<Uuid>,
        Option<String>,
        String,
        String,
        String,
        String,
        OffsetDateTime,
    );
    let rows: Vec<LockRow> = sqlx::query_as(
        "SELECT l.resource_lock_id, c.revision, c.repository_id, c.worktree_id, c.canonical_branch,
                c.resource_kind, c.selector, c.access_mode, l.protection, l.expires_at
         FROM aw.resource_locks l
         JOIN aw.resource_claims c
           ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
         WHERE l.workspace_id = $1 AND l.resource_lock_id = ANY($2)
         ORDER BY l.resource_lock_id ASC",
    )
    .bind(workspace_id)
    .bind(&acquisition.lock_ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let mut locks = Vec::new();
    for (
        lock_id,
        claim_revision,
        repository_id,
        worktree_id,
        branch,
        kind,
        selector,
        access_mode,
        protection,
        expires_at,
    ) in rows
    {
        let Some(repository_id) = repository_id else {
            return Err(TaskFailure::Unavailable);
        };
        locks.push(
            LockView {
                lock_id,
                task_id,
                lease_id: lease.lease_id,
                claim_revision,
                repository_id,
                worktree_id,
                branch,
                kind,
                selector,
                access_mode,
                protection,
                expires_at,
                status: "active",
            }
            .document(),
        );
    }
    if locks.len() != command.resources.len() {
        return Err(TaskFailure::Unavailable);
    }
    let mut warnings = Vec::with_capacity(acquisition.conflicts.len());
    for conflict in &acquisition.conflicts {
        let visible = if conflict.lock_project_id == record.project_id {
            true
        } else {
            apply_gate(
                gate_project(
                    &mut tx,
                    &access,
                    workspace_id,
                    conflict.lock_project_id,
                    Action::ProjectsRead,
                    at,
                )
                .await?,
            )
            .is_ok()
        };
        warnings.push(resource::conflict_value(conflict, false, visible));
    }
    let body = json!({ "locks": locks, "warnings": warnings });
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::AcquireTaskLocks,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 201,
            body,
            target_type: "task",
            succeeded: true,
            action: "resources.declare",
            version: revision,
            session_id: lease.session_id,
            facts: vec![("task.changed", "task", task_id, revision, "updated")],
        },
        at,
    )
    .await
}

async fn release_lock(pool: &PgPool, command: ReleaseLock) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let lock_id = uuid_of(command.lock_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "expected_revision": command.expected_revision,
        "lock_id": lock_id.to_string(),
        "reason": command.reason,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::ReleaseLock.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    let declare = gate_project(
        &mut tx,
        &access,
        workspace_id,
        record.project_id,
        Action::ResourcesDeclare,
        at,
    )
    .await?;
    let override_gate = gate_project(
        &mut tx,
        &access,
        workspace_id,
        record.project_id,
        Action::ResourcesOverride,
        at,
    )
    .await?;
    if declare == Gate::Hidden && override_gate == Gate::Hidden {
        return Err(TaskFailure::NotFound);
    }
    if declare != Gate::Allowed && override_gate != Gate::Allowed {
        return Err(TaskFailure::PermissionDenied);
    }
    let row = sqlx::query(
        "SELECT l.lease_id AS lease_id, l.expires_at AS lock_expires, l.released_at AS released_at,
                c.revision AS claim_revision, c.repository_id AS repository_id,
                c.worktree_id AS worktree_id, c.canonical_branch AS branch,
                c.resource_kind AS kind, c.selector AS selector, c.access_mode AS access_mode,
                ls.state AS lease_state, ls.issued_at AS lease_issued, ls.expires_at AS lease_expires, ls.ended_at AS lease_ended,
                ls.generation AS generation, ls.attempt_id AS attempt_id,
                a.owner_principal_id AS owner_id, a.session_id AS session_id,
                a.api_token_id AS token_id, a.user_id AS user_id, a.web_session_id AS web_session_id
         FROM aw.resource_locks l
         JOIN aw.resource_claims c
           ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
         JOIN aw.task_leases ls
           ON ls.workspace_id = l.workspace_id AND ls.lease_id = l.lease_id
         JOIN aw.task_attempts a
           ON a.workspace_id = ls.workspace_id AND a.attempt_id = ls.attempt_id
         WHERE l.workspace_id = $1 AND l.task_id = $2 AND l.resource_lock_id = $3
         FOR UPDATE OF l",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(lock_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    let lease_id: Uuid = row.try_get("lease_id").map_err(unavailable)?;
    let lock_expires: OffsetDateTime = row.try_get("lock_expires").map_err(unavailable)?;
    let released_at: Option<OffsetDateTime> = row.try_get("released_at").map_err(unavailable)?;
    let claim_revision: i64 = row.try_get("claim_revision").map_err(unavailable)?;
    let repository_id: Option<Uuid> = row.try_get("repository_id").map_err(unavailable)?;
    let worktree_id: Option<Uuid> = row.try_get("worktree_id").map_err(unavailable)?;
    let branch: Option<String> = row.try_get("branch").map_err(unavailable)?;
    let kind: String = row.try_get("kind").map_err(unavailable)?;
    let selector: String = row.try_get("selector").map_err(unavailable)?;
    let access_mode: String = row.try_get("access_mode").map_err(unavailable)?;
    let lease_state: String = row.try_get("lease_state").map_err(unavailable)?;
    let lease_issued: OffsetDateTime = row.try_get("lease_issued").map_err(unavailable)?;
    let lease_expires: OffsetDateTime = row.try_get("lease_expires").map_err(unavailable)?;
    let lease_ended: Option<OffsetDateTime> = row.try_get("lease_ended").map_err(unavailable)?;
    let generation: i64 = row.try_get("generation").map_err(unavailable)?;
    let attempt_id: Uuid = row.try_get("attempt_id").map_err(unavailable)?;
    let owner_id: Uuid = row.try_get("owner_id").map_err(unavailable)?;
    let session_id: Option<Uuid> = row.try_get("session_id").map_err(unavailable)?;
    let token_id: Option<Uuid> = row.try_get("token_id").map_err(unavailable)?;
    let user_id: Option<Uuid> = row.try_get("user_id").map_err(unavailable)?;
    let web_session_id: Option<Uuid> = row.try_get("web_session_id").map_err(unavailable)?;
    let Some(repository_id) = repository_id else {
        return Err(TaskFailure::Unavailable);
    };
    let reject = |tx, failure: TaskFailure| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::ReleaseLock,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "resources.declare",
                version: record.revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if released_at.is_some() {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    let owned_lease = LiveLease {
        lease_id,
        attempt_id,
        generation,
        revision: 1,
        state: lease_state.clone(),
        issued_at: lease_issued,
        expires_at: lease_expires,
        owner_id,
        session_id,
        token_id,
        user_id,
        web_session_id,
    };
    let fence_matches = command.ownership.is_none_or(|ownership| {
        uuid_of(ownership.attempt_id) == attempt_id
            && uuid_of(ownership.lease_id) == lease_id
            && ownership.generation == generation
    });
    let owns = fence_matches
        && binding_matches(&access, &owned_lease)
        && lease_ended.is_none()
        && lease_expires > at;
    if !owns && override_gate != Gate::Allowed {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
        )
        .await;
    }
    sqlx::query(
        "UPDATE aw.resource_locks SET released_at = $3
         WHERE workspace_id = $1 AND resource_lock_id = $2 AND released_at IS NULL",
    )
    .bind(workspace_id)
    .bind(lock_id)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let _revision = save_revision(&mut tx, workspace_id, task_id, at, None, None).await?;
    let mut resource = json!({
        "repository_id": repository_id.to_string(),
        "kind": kind,
        "path": selector,
        "access": access_mode,
    });
    if let Some(worktree_id) = worktree_id {
        resource["worktree_id"] = json!(worktree_id.to_string());
    }
    if let Some(branch) = branch {
        resource["branch"] = json!(branch);
    }
    let body = json!({
        "resource_lock_id": lock_id.to_string(),
        "task_id": task_id.to_string(),
        "lease_id": lease_id.to_string(),
        "revision": claim_revision.to_string(),
        "resource": resource,
        "protection": "advisory",
        "expires_at": format_ts(lock_expires),
        "status": "released",
    });
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::ReleaseLock,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "resources.declare",
            version: record.revision,
            session_id,
            facts: vec![("task.changed", "task", task_id, record.revision, "updated")],
        },
        at,
    )
    .await
}

async fn override_conflict(
    pool: &PgPool,
    command: OverrideConflict,
) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let conflict_id = uuid_of(command.conflict_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "conflict_id": conflict_id.to_string(),
        "expected_revision": command.expected_revision,
        "reason": command.reason,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::OverrideConflict.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(user_id) = access.user_id else {
        return Err(TaskFailure::PermissionDenied);
    };
    let row: Option<(Uuid, String, String, i64, Uuid)> = sqlx::query_as(
        "SELECT c.requesting_claim_id, c.assessment, c.reason, c.revision, rc.project_id
         FROM aw.resource_conflicts c
         JOIN aw.resource_claims rc
           ON rc.workspace_id = c.workspace_id AND rc.resource_claim_id = c.requesting_claim_id
         WHERE c.workspace_id = $1 AND c.conflict_id = $2 AND rc.task_id = $3
         FOR UPDATE OF c",
    )
    .bind(workspace_id)
    .bind(conflict_id)
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some((requesting_claim_id, assessment, conflict_reason, revision, project_id)) = row else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::ResourcesOverride,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::OverrideConflict,
                fingerprint: &digest,
                target_id: task_id,
                project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "resources.override",
                version: revision,
                session_id: None,
                facts: Vec::new(),
            },
            at,
        )
    };
    if revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
        )
        .await;
    }
    if !matches!(assessment.as_str(), "block" | "indeterminate") {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
        )
        .await;
    }
    let audit_id = Uuid::new_v4();
    let override_id = Uuid::new_v4();
    let expires = at + Duration::seconds(OVERRIDE_SECONDS);
    outbox::insert_audit_id(
        &mut tx,
        audit_id,
        Audit {
            workspace_id,
            project_id: Some(project_id),
            actor_id: access.principal_id,
            session_id: None,
            operation_id: Some(operation_id),
            target_type: "conflict",
            target_id: conflict_id,
            target_version: revision,
            action: "resources.override",
            result: "succeeded",
            reason: Some(&command.reason),
            at,
            request_id: access.request_id,
        },
    )
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO aw.resource_conflict_overrides (
            workspace_id, override_id, conflict_id, conflict_revision, assessment, task_id,
            requesting_claim_id, authorized_by_principal_id, authorized_by_user_id, audit_id,
            reason, created_at, expires_at
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    )
    .bind(workspace_id)
    .bind(override_id)
    .bind(conflict_id)
    .bind(revision)
    .bind(&assessment)
    .bind(task_id)
    .bind(requesting_claim_id)
    .bind(access.principal_id)
    .bind(user_id)
    .bind(audit_id)
    .bind(&command.reason)
    .bind(at)
    .bind(expires)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let body = json!({
        "override_id": override_id.to_string(),
        "conflict": {
            "conflict_id": conflict_id.to_string(),
            "state": "overridden",
            "reason": conflict_reason,
            "revision": revision.to_string(),
            "protection": "advisory",
        },
        "expires_at": format_ts(expires),
    });
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::OverrideConflict,
            fingerprint: &digest,
            target_id: task_id,
            project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "resources.override",
            version: revision,
            session_id: None,
            facts: vec![(
                "resource.overridden",
                "conflict",
                conflict_id,
                revision,
                "updated",
            )],
        },
        at,
    )
    .await
}

pub(super) fn epoch_us(value: OffsetDateTime) -> Result<i128, TaskFailure> {
    value
        .unix_timestamp_nanos()
        .checked_div(1_000)
        .ok_or(TaskFailure::Unavailable)
}

pub(super) fn from_epoch_us(micros: i128) -> Result<OffsetDateTime, TaskFailure> {
    let nanos = micros.checked_mul(1_000).ok_or(TaskFailure::Unavailable)?;
    OffsetDateTime::from_unix_timestamp_nanos(nanos).map_err(|_| TaskFailure::Unavailable)
}

fn owned_by(
    lease: &LiveLease,
    attempt_id: [u8; 16],
    lease_id: [u8; 16],
    generation: i64,
    access: &Access,
) -> bool {
    lease.attempt_id.as_bytes() == &attempt_id
        && lease.lease_id.as_bytes() == &lease_id
        && lease.generation == generation
        && binding_matches(access, lease)
}

fn loss_cause(stored: &str) -> &'static str {
    match stored {
        "lease_expired" | "deadline" => "lease_expired",
        "revoked" => "revoked",
        "released" | "release_for_recovery" => "released",
        "quota" => "quota",
        "confirmed_stop" => "confirmed_stop",
        _ => "unknown",
    }
}

fn bounded_completeness(stored: &str) -> &'static str {
    match stored {
        "partial" => "partial",
        "unknown" => "unknown",
        _ => "partial",
    }
}

async fn hold_ceiling(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    lease_id: Uuid,
) -> Result<Option<OffsetDateTime>, TaskFailure> {
    sqlx::query_scalar(
        "SELECT renew_until FROM aw.task_holds
         WHERE workspace_id = $1 AND task_id = $2 AND cleared_at IS NULL AND retained_lease_id = $3",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(lease_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn lease_body(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    lease: &LiveLease,
    expires_at: OffsetDateTime,
    revision: i64,
) -> Result<Value, TaskFailure> {
    let owner = actor_value(tx, workspace_id, lease.owner_id, lease.session_id).await?;
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(lease.owner_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(json!({
        "lease_id": lease.lease_id.to_string(),
        "attempt_id": lease.attempt_id.to_string(),
        "task_id": task_id.to_string(),
        "agent_id": kind.as_deref().filter(|kind| *kind == "agent").map(|_| lease.owner_id.to_string()),
        "session_id": lease.session_id.map(|id| id.to_string()),
        "generation": lease.generation.to_string(),
        "revision": revision.to_string(),
        "status": "active",
        "expires_at": format_ts(expires_at),
        "owner": owner,
    }))
}

#[allow(clippy::type_complexity)]
async fn recovery_body(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
    recovery_id: Uuid,
) -> Result<Value, TaskFailure> {
    let row: Option<(
        Uuid,
        i64,
        String,
        String,
        String,
        Value,
        OffsetDateTime,
        Option<Uuid>,
        Uuid,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT p.attempt_id, p.revision, p.state, p.completeness, p.observed_loss_cause,
                p.missing_evidence, p.created_at, p.checkpoint_id, a.owner_principal_id, a.session_id
         FROM aw.recovery_packages p
         JOIN aw.task_attempts a ON a.workspace_id = p.workspace_id AND a.attempt_id = p.attempt_id
         WHERE p.workspace_id = $1 AND p.task_id = $2 AND p.recovery_package_id = $3",
    )
    .bind(workspace_id)
    .bind(task_id)
    .bind(recovery_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((
        attempt_id,
        revision,
        state,
        completeness,
        cause,
        missing,
        created,
        checkpoint,
        owner,
        _session,
    )) = row
    else {
        return Err(TaskFailure::NotFound);
    };
    let owner_body = actor_value(tx, workspace_id, owner, None).await?;
    let kind = owner_body.get("kind").and_then(Value::as_str);
    let gaps = missing
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| !item.contains('/') && !item.contains('\\'))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| {
            vec![
                "artifact bytes were not verified".to_owned(),
                "git evidence is absent".to_owned(),
            ]
        });
    let components: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT component_kind, status, reason
         FROM aw.recovery_components
         WHERE workspace_id = $1 AND recovery_package_id = $2
         ORDER BY component_kind",
    )
    .bind(workspace_id)
    .bind(recovery_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let components = components
        .into_iter()
        .map(|(kind, status, reason)| {
            let status = match status.as_str() {
                "verified" | "reported" | "missing" | "unavailable" | "unknown" => status,
                _ => "unknown".to_owned(),
            };
            let mut item = json!({"kind": kind, "status": status});
            if let Some(reason) = reason
                .filter(|value| !value.is_empty() && !value.contains('/') && !value.contains('\\'))
            {
                item["reason"] = json!(reason);
            }
            item
        })
        .collect::<Vec<_>>();
    let mut body = json!({
        "recovery_id": recovery_id.to_string(),
        "task_id": task_id.to_string(),
        "attempt_id": attempt_id.to_string(),
        "revision": revision.to_string(),
        "status": state,
        "completeness": bounded_completeness(&completeness),
        "cause": loss_cause(&cause),
        "missing": gaps,
        "created_at": format_ts(created),
        "prior_owner": owner_body,
        "components": components,
    });
    if kind == Some("agent") {
        body["prior_agent_id"] = json!(owner.to_string());
    } else {
        body["prior_agent_id"] = Value::Null;
    }
    if let Some(checkpoint) = checkpoint {
        body["checkpoint_id"] = json!(checkpoint.to_string());
    }
    Ok(body)
}

fn cursor_mac(
    key: &[u8; 32],
    workspace_id: Uuid,
    principal_id: Uuid,
    epoch: i64,
    position: i64,
    task_id: Uuid,
) -> Result<[u8; 32], TaskFailure> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| TaskFailure::Unavailable)?;
    mac.update(b"aw/event-cursor/v1\0");
    mac.update(workspace_id.as_bytes());
    mac.update(principal_id.as_bytes());
    mac.update(&epoch.to_le_bytes());
    mac.update(&position.to_le_bytes());
    mac.update(b"task");
    mac.update(task_id.as_bytes());
    Ok(mac.finalize().into_bytes().into())
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

pub(super) fn hex_decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    let bytes = text.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (index, slot) in out.iter_mut().enumerate() {
        let high = hex_nibble(bytes[index * 2])?;
        let low = hex_nibble(bytes[index * 2 + 1])?;
        *slot = (high << 4) | low;
    }
    Some(out)
}

fn encode_cursor(
    key: &[u8; 32],
    workspace_id: Uuid,
    principal_id: Uuid,
    epoch: i64,
    position: i64,
    task_id: Uuid,
) -> Result<String, TaskFailure> {
    let mac = cursor_mac(key, workspace_id, principal_id, epoch, position, task_id)?;
    Ok(format!(
        "ev1.{epoch}.{position}.{}.{}",
        hex_encode(task_id.as_bytes()),
        hex_encode(&mac)
    ))
}

fn decode_cursor(
    key: &[u8; 32],
    workspace_id: Uuid,
    principal_id: Uuid,
    task_id: Uuid,
    token: &str,
) -> Result<(i64, i64), TaskFailure> {
    let mut parts = token.split('.');
    let (Some("ev1"), Some(epoch), Some(position), Some(task_hex), Some(mac_hex), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(TaskFailure::Cursor);
    };
    let epoch: i64 = epoch.parse().map_err(|_| TaskFailure::Cursor)?;
    let position: i64 = position.parse().map_err(|_| TaskFailure::Cursor)?;
    if epoch < 0 || position < 0 {
        return Err(TaskFailure::Cursor);
    }
    let task_bytes: [u8; 16] = hex_decode(task_hex).ok_or(TaskFailure::Cursor)?;
    let presented: [u8; 32] = hex_decode(mac_hex).ok_or(TaskFailure::Cursor)?;
    if task_bytes != *task_id.as_bytes() {
        return Err(TaskFailure::Cursor);
    }
    let expected = cursor_mac(key, workspace_id, principal_id, epoch, position, task_id)?;
    if !bool::from(expected.ct_eq(&presented)) {
        return Err(TaskFailure::Cursor);
    }
    Ok((epoch, position))
}

async fn clock_marks(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
) -> Result<(i64, i64), TaskFailure> {
    sqlx::query_as(
        "SELECT high_water, retained_through FROM aw.workspace_clocks WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn renew_lease(pool: &PgPool, command: RenewLease) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_lease_revision < 1 || command.lease_id != command.ownership.lease_id {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
        "expected_lease_revision": command.expected_lease_revision,
        "generation": command.ownership.generation,
        "lease_id": uuid_of(command.lease_id).to_string(),
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::RenewLease.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksRenew,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure, facts: Vec<FactRow>| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::RenewLease,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.renew",
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            facts,
        )
        .await;
    }
    let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    if !owned_by(
        &lease,
        command.ownership.attempt_id,
        command.ownership.lease_id,
        command.ownership.generation,
        &access,
    ) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    }
    if lease.revision != command.expected_lease_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
            Vec::new(),
        )
        .await;
    }
    let ceiling = hold_ceiling(&mut tx, workspace_id, task_id, lease.lease_id).await?;
    let decision = task::renew_idle(
        epoch_us(at)?,
        epoch_us(lease.issued_at)?,
        epoch_us(lease.expires_at)?,
        ceiling.map(epoch_us).transpose()?,
    );
    let next = match decision {
        RenewIdle::Advance(micros) => from_epoch_us(micros)?,
        RenewIdle::Expired => {
            let facts = finish_loss(
                &mut tx,
                workspace_id,
                task_id,
                at,
                "expired",
                "absolute_fence",
                "lease_expired",
                "lease.expired",
            )
            .await?
            .unwrap_or_default();
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
                facts,
            )
            .await;
        }
        RenewIdle::FenceBlocks => {
            return reject(
                tx,
                TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
                Vec::new(),
            )
            .await;
        }
    };
    let revision: i64 = sqlx::query_scalar(
        "UPDATE aw.task_leases SET expires_at = $3, revision = revision + 1
         WHERE workspace_id = $1 AND lease_id = $2 AND ended_at IS NULL AND revision = $4
         RETURNING revision",
    )
    .bind(workspace_id)
    .bind(lease.lease_id)
    .bind(next)
    .bind(lease.revision)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::Conflict(
        aw_application::task::TaskConflict::Revision,
    ))?;
    sqlx::query(
        "UPDATE aw.resource_locks SET expires_at = $3
         WHERE workspace_id = $1 AND lease_id = $2 AND released_at IS NULL AND expires_at < $3",
    )
    .bind(workspace_id)
    .bind(lease.lease_id)
    .bind(next)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let body = lease_body(&mut tx, workspace_id, task_id, &lease, next, revision).await?;
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::RenewLease,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.renew",
            version: record.revision,
            session_id: lease.session_id,
            facts: vec![(
                "lease.renewed",
                "lease",
                lease.lease_id,
                revision,
                "updated",
            )],
        },
        at,
    )
    .await
}

fn checkpoint_text(
    items: &[String],
    current: &str,
    blocker: Option<&str>,
) -> Result<(), TaskFailure> {
    if items.len() > 60 || current.chars().count() > 16_000 {
        return Err(TaskFailure::InvalidRequest);
    }
    task::body_text(current).map_err(|_| TaskFailure::InvalidRequest)?;
    for item in items {
        task::body_text(item).map_err(|_| TaskFailure::InvalidRequest)?;
    }
    if let Some(blocker) = blocker {
        reason_text(blocker)?;
    }
    Ok(())
}

async fn save_checkpoint(
    pool: &PgPool,
    command: SaveCheckpoint,
) -> Result<TaskOutcome, TaskFailure> {
    if command.expected_revision < 1
        || !matches!(
            command.dirty_state.as_str(),
            "clean" | "portable" | "unavailable" | "unknown"
        )
    {
        return Err(TaskFailure::InvalidRequest);
    }
    if command.completed.len() > 30 || command.remaining.len() > 30 {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut lines = command.completed.clone();
    lines.extend(command.remaining.iter().cloned());
    checkpoint_text(&lines, &command.current, command.blocker.as_deref())?;
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let canonical = json!({
        "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
        "blocker": command.blocker,
        "completed": command.completed,
        "current": command.current,
        "dirty_state": command.dirty_state,
        "evidence_refs": command.evidence_refs,
        "expected_revision": command.expected_revision,
        "generation": command.ownership.generation,
        "lease_id": uuid_of(command.ownership.lease_id).to_string(),
        "remaining": command.remaining,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::SaveCheckpoint.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksCheckpoint,
            at,
        )
        .await?,
    )?;
    let reject = |tx, failure: TaskFailure, facts: Vec<FactRow>| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::SaveCheckpoint,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.checkpoint",
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            facts,
        )
        .await;
    }
    let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    if !owned_by(
        &lease,
        command.ownership.attempt_id,
        command.ownership.lease_id,
        command.ownership.generation,
        &access,
    ) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
            Vec::new(),
        )
        .await;
    }
    if command.evidence_refs {
        return reject(
            tx,
            TaskFailure::Unprocessable("invalid_reference"),
            Vec::new(),
        )
        .await;
    }
    let completeness = if matches!(command.dirty_state.as_str(), "unavailable" | "portable") {
        "partial"
    } else {
        "unknown"
    };
    let progress = json!({
        "blocker": command.blocker,
        "completed": command.completed,
        "current": command.current,
        "dirty_state": command.dirty_state,
        "artifact_bytes": "absent",
        "git": "absent",
        "remaining": command.remaining,
    });
    if serde_json::to_vec(&progress)
        .map_err(|_| TaskFailure::Unavailable)?
        .len()
        > 256 * 1024
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM aw.checkpoints
         WHERE workspace_id = $1 AND attempt_id = $2",
    )
    .bind(workspace_id)
    .bind(lease.attempt_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    let checkpoint_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.checkpoints (
            workspace_id, checkpoint_id, task_id, attempt_id, generation, version,
            author_principal_id, progress, recovery_completeness, created_at
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(workspace_id)
    .bind(checkpoint_id)
    .bind(task_id)
    .bind(lease.attempt_id)
    .bind(lease.generation)
    .bind(version)
    .bind(access.principal_id)
    .bind(&progress)
    .bind(completeness)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE aw.task_attempts SET current_checkpoint_id = $3
         WHERE workspace_id = $1 AND attempt_id = $2 AND ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(lease.attempt_id)
    .bind(checkpoint_id)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    let task_revision = save_revision(&mut tx, workspace_id, task_id, at, None, None).await?;
    let author = actor_value(&mut tx, workspace_id, access.principal_id, lease.session_id).await?;
    let mut body = json!({
        "checkpoint_id": checkpoint_id.to_string(),
        "task_id": task_id.to_string(),
        "attempt_id": lease.attempt_id.to_string(),
        "generation": lease.generation.to_string(),
        "revision": version.to_string(),
        "author": author,
        "created_at": format_ts(at),
        "completeness": completeness,
        "completed": command.completed,
        "current": command.current,
        "remaining": command.remaining,
        "dirty_state": command.dirty_state,
    });
    if let Some(blocker) = &command.blocker {
        body["blocker"] = json!(blocker);
    }
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::SaveCheckpoint,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 201,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.checkpoint",
            version: task_revision,
            session_id: lease.session_id,
            facts: vec![
                (
                    "checkpoint.saved",
                    "checkpoint",
                    checkpoint_id,
                    version,
                    "created",
                ),
                ("task.changed", "task", task_id, task_revision, "updated"),
            ],
        },
        at,
    )
    .await
}

async fn release_lease(pool: &PgPool, command: ReleaseLease) -> Result<TaskOutcome, TaskFailure> {
    reason_text(&command.reason)?;
    if command.expected_revision < 1 || command.lease_id != command.ownership.lease_id {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let checkpoint_id = command.checkpoint_id.map(uuid_of);
    let canonical = json!({
        "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
        "checkpoint_id": checkpoint_id.map(|id| id.to_string()),
        "expected_revision": command.expected_revision,
        "generation": command.ownership.generation,
        "lease_id": uuid_of(command.lease_id).to_string(),
        "reason": command.reason,
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::ReleaseLease.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    if task_is_archived(&mut tx, workspace_id, task_id).await? {
        return Err(TaskFailure::NotFound);
    }
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksHandoff,
            at,
        )
        .await?,
    )?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let reject = |tx, failure: TaskFailure, facts: Vec<FactRow>| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::ReleaseLease,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.handoff",
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            facts,
        )
        .await;
    }
    let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    if !owned_by(
        &lease,
        command.ownership.attempt_id,
        command.ownership.lease_id,
        command.ownership.generation,
        &access,
    ) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
            Vec::new(),
        )
        .await;
    }
    if let Some(checkpoint_id) = checkpoint_id {
        let current: Option<Uuid> = sqlx::query_scalar(
            "SELECT current_checkpoint_id FROM aw.task_attempts
             WHERE workspace_id = $1 AND attempt_id = $2",
        )
        .bind(workspace_id)
        .bind(lease.attempt_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if current != Some(checkpoint_id) {
            return reject(
                tx,
                TaskFailure::Unprocessable("invalid_reference"),
                Vec::new(),
            )
            .await;
        }
    }
    let Some(closed) = close_lease(
        &mut tx,
        workspace_id,
        task_id,
        at,
        "released",
        &command.reason,
        "released",
    )
    .await?
    else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    let revision = save_revision(
        &mut tx,
        workspace_id,
        task_id,
        at,
        Some("worker_lost"),
        Some(closed.recovery_id),
    )
    .await?;
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = json!({
        "task": task_document(&mut tx, workspace_id, task_id, &record).await?,
        "recovery": recovery_body(&mut tx, workspace_id, task_id, closed.recovery_id).await?,
    });
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::ReleaseLease,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.handoff",
            version: revision,
            session_id: lease.session_id,
            facts: vec![
                (
                    "lease.released",
                    "lease",
                    closed.lease_id,
                    closed.lease_revision,
                    "updated",
                ),
                ("task.worker_lost", "task", task_id, revision, "updated"),
                (
                    "recovery.changed",
                    "recovery",
                    closed.recovery_id,
                    1,
                    "created",
                ),
            ],
        },
        at,
    )
    .await
}

fn handoff_cause(reason: &str) -> Result<&'static str, TaskFailure> {
    match reason {
        "requested" | "other" => Ok("released"),
        "quota" => Ok("quota"),
        "stopping" => Ok("confirmed_stop"),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

async fn hold_disposition(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    task_id: Uuid,
) -> Result<Option<String>, TaskFailure> {
    sqlx::query_scalar(
        "SELECT lease_disposition FROM aw.task_holds
         WHERE workspace_id = $1 AND task_id = $2 AND cleared_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

async fn handoff_task(pool: &PgPool, command: HandoffTask) -> Result<TaskOutcome, TaskFailure> {
    let cause = handoff_cause(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let operation_id = uuid_of(command.operation_id);
    let checkpoint_id = uuid_of(command.checkpoint_id);
    let recipient = command.recipient_principal_id.map(uuid_of);
    let canonical = json!({
        "attempt_id": uuid_of(command.ownership.attempt_id).to_string(),
        "checkpoint_id": checkpoint_id.to_string(),
        "expected_revision": command.expected_revision,
        "generation": command.ownership.generation,
        "lease_id": uuid_of(command.ownership.lease_id).to_string(),
        "reason": command.reason,
        "recipient_principal_id": recipient.map(|id| id.to_string()),
        "task_id": task_id.to_string(),
    });
    let digest = fingerprint(OperationKind::HandoffTask.as_str(), &canonical)?;
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, true).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, true).await? else {
        return Err(TaskFailure::NotFound);
    };
    if task_is_archived(&mut tx, workspace_id, task_id).await? {
        return Err(TaskFailure::NotFound);
    }
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::TasksHandoff,
            at,
        )
        .await?,
    )?;
    if let Some(prior) = replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await? {
        tx.commit().await.map_err(unavailable)?;
        return Ok(prior);
    }
    let reject = |tx, failure: TaskFailure, facts: Vec<FactRow>| {
        commit_effect(
            tx,
            &access,
            workspace_id,
            operation_id,
            Effect {
                kind: OperationKind::HandoffTask,
                fingerprint: &digest,
                target_id: task_id,
                project_id: record.project_id,
                status: failure.status(),
                body: failure_body(failure),
                target_type: "task",
                succeeded: false,
                action: "tasks.handoff",
                version: record.revision,
                session_id: None,
                facts,
            },
            at,
        )
    };
    if let Some(facts) = expire_if_due(&mut tx, workspace_id, task_id, at).await? {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            facts,
        )
        .await;
    }
    let Some(lease) = live_lease(&mut tx, workspace_id, task_id).await? else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    if !owned_by(
        &lease,
        command.ownership.attempt_id,
        command.ownership.lease_id,
        command.ownership.generation,
        &access,
    ) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    }
    if let Some(disposition) = hold_disposition(&mut tx, workspace_id, task_id).await?
        && (recipient.is_some() || disposition != "retain")
    {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::SchedulingHeld),
            Vec::new(),
        )
        .await;
    }
    if record.revision != command.expected_revision {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::Revision),
            Vec::new(),
        )
        .await;
    }
    if !matches!(record.state.as_str(), "claimed" | "working" | "blocked") {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::InvalidTransition),
            Vec::new(),
        )
        .await;
    }
    let current: Option<Uuid> = sqlx::query_scalar(
        "SELECT current_checkpoint_id FROM aw.task_attempts
         WHERE workspace_id = $1 AND attempt_id = $2",
    )
    .bind(workspace_id)
    .bind(lease.attempt_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    if current != Some(checkpoint_id) {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::RecoveryBlocked),
            Vec::new(),
        )
        .await;
    }
    if let Some(recipient_id) = recipient {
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
        let eligible: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM aw.principals p
                LEFT JOIN aw.memberships m
                  ON m.workspace_id = p.workspace_id AND m.principal_id = p.principal_id
                LEFT JOIN aw.agents a
                  ON a.workspace_id = p.workspace_id AND a.agent_id = p.principal_id
                JOIN aw.projects pr
                  ON pr.workspace_id = p.workspace_id AND pr.project_id = $3
                WHERE p.workspace_id = $1 AND p.principal_id = $2 AND p.disabled_at IS NULL
                  AND (p.kind <> 'human' OR m.removed_at IS NULL)
                  AND (p.kind <> 'agent' OR a.lifetime_ends_at IS NULL OR a.lifetime_ends_at > $4)
                  AND (
                      pr.visibility = 'workspace'
                      OR (p.kind = 'human' AND m.role = 'owner')
                      OR EXISTS (
                          SELECT 1 FROM aw.project_grants g
                          WHERE g.workspace_id = p.workspace_id
                            AND g.project_id = pr.project_id
                            AND g.principal_id = p.principal_id
                            AND g.revoked_at IS NULL
                            AND (g.expires_at IS NULL OR g.expires_at > $4)
                            AND (
                                g.permission_scope->'scopes' ? 'tasks.read'
                                OR g.permission_scope->'scopes' ? 'projects.read'
                            )
                      )
                  )
             )",
        )
        .bind(workspace_id)
        .bind(recipient_id)
        .bind(record.project_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !eligible {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
    }
    let Some(closed) = close_lease(
        &mut tx,
        workspace_id,
        task_id,
        at,
        "released",
        &command.reason,
        cause,
    )
    .await?
    else {
        return reject(
            tx,
            TaskFailure::Conflict(aw_application::task::TaskConflict::StaleFence),
            Vec::new(),
        )
        .await;
    };
    let mut facts = vec![
        (
            "lease.released",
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
    ];
    if let Some(recipient_id) = recipient {
        sqlx::query(
            "UPDATE aw.task_assignments SET ended_at = $3
             WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(task_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO aw.task_assignments (
                workspace_id, assignment_id, task_id, assignee_principal_id,
                assigned_by_principal_id, assigned_at
             ) VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(workspace_id)
        .bind(Uuid::new_v4())
        .bind(task_id)
        .bind(recipient_id)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    let revision = save_revision(
        &mut tx,
        workspace_id,
        task_id,
        at,
        Some("worker_lost"),
        Some(closed.recovery_id),
    )
    .await?;
    if recipient.is_some() {
        facts.push(("task.assigned", "task", task_id, revision, "updated"));
    }
    facts.insert(
        1,
        ("task.worker_lost", "task", task_id, revision, "updated"),
    );
    let record = load_task(&mut tx, workspace_id, task_id, false)
        .await?
        .ok_or(TaskFailure::Unavailable)?;
    let body = json!({
        "task": task_document(&mut tx, workspace_id, task_id, &record).await?,
        "recovery": recovery_body(&mut tx, workspace_id, task_id, closed.recovery_id).await?,
    });
    commit_effect(
        tx,
        &access,
        workspace_id,
        operation_id,
        Effect {
            kind: OperationKind::HandoffTask,
            fingerprint: &digest,
            target_id: task_id,
            project_id: record.project_id,
            status: 200,
            body,
            target_type: "task",
            succeeded: true,
            action: "tasks.handoff",
            version: revision,
            session_id: lease.session_id,
            facts,
        },
        at,
    )
    .await
}

async fn get_recovery(pool: &PgPool, command: ReadRecovery) -> Result<TaskOutcome, TaskFailure> {
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let recovery_id = uuid_of(command.recovery_id);
    let (mut tx, access, at, _) = begin(pool, &command.proof, workspace_id, false).await?;
    if !access.allows(Action::RecoveryRead) {
        return Err(TaskFailure::PermissionDenied);
    }
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::RecoveryRead,
            at,
        )
        .await?,
    )?;
    let body = recovery_body(&mut tx, workspace_id, task_id, recovery_id).await?;
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

async fn event_snapshot(pool: &PgPool, command: EventSnapshot) -> Result<TaskOutcome, TaskFailure> {
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::EventsRead,
            at,
        )
        .await?,
    )?;
    let (high_water, _) = clock_marks(&mut tx, workspace_id).await?;
    let task_body = task_document(&mut tx, workspace_id, task_id, &record).await?;
    let cursor = encode_cursor(
        &command.cursor_key,
        workspace_id,
        access.principal_id,
        epoch,
        high_water,
        task_id,
    )?;
    let body = json!({
        "snapshot_id": Uuid::new_v4().to_string(),
        "projection": {"kind": "task", "task_id": task_id.to_string()},
        "as_of": format_ts(at),
        "items": [{
            "ref": {
                "kind": "task",
                "id": task_id.to_string(),
                "project_id": record.project_id.to_string(),
                "revision": record.revision.to_string()
            },
            "scope": "visible",
            "value": task_body
        }],
        "next_cursor": Value::Null,
        "resume_cursor": cursor,
    });
    let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(TaskOutcome {
        status: 200,
        body_json,
        replay: false,
    })
}

async fn poll_events(pool: &PgPool, command: EventPoll) -> Result<TaskOutcome, TaskFailure> {
    let batch = scan_events(pool, &command, true).await?;
    let body = json!({
        "delivery": "bounded_poll",
        "live": false,
        "events": batch.events.into_iter().map(|(_, event)| event).collect::<Vec<_>>(),
        "resume_cursor": batch.resume_cursor,
    });
    Ok(TaskOutcome {
        status: 200,
        body_json: serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?,
        replay: false,
    })
}

struct EventBatch {
    project_id: Uuid,
    after: i64,
    through: i64,
    events: Vec<(i64, Value)>,
    resume_cursor: String,
}

#[allow(clippy::type_complexity)]
async fn scan_events(
    pool: &PgPool,
    command: &EventPoll,
    include_recovery: bool,
) -> Result<EventBatch, TaskFailure> {
    let cursor = match (&command.cursor, &command.last_event_id) {
        (None, None) => return Err(TaskFailure::Precondition("precondition_required")),
        (Some(cursor), Some(header)) if cursor != header => return Err(TaskFailure::Cursor),
        (Some(cursor), _) | (_, Some(cursor)) => cursor,
    };
    let workspace_id = uuid_of(command.workspace_id);
    let task_id = uuid_of(command.task_id);
    let (mut tx, access, at, epoch) = begin(pool, &command.proof, workspace_id, false).await?;
    let Some(record) = load_task(&mut tx, workspace_id, task_id, false).await? else {
        return Err(TaskFailure::NotFound);
    };
    apply_gate(
        gate_project(
            &mut tx,
            &access,
            workspace_id,
            record.project_id,
            Action::EventsRead,
            at,
        )
        .await?,
    )?;
    let (cursor_epoch, position) = decode_cursor(
        &command.cursor_key,
        workspace_id,
        access.principal_id,
        task_id,
        cursor,
    )?;
    if cursor_epoch != epoch {
        return Err(TaskFailure::Conflict(
            aw_application::task::TaskConflict::ScopeChanged,
        ));
    }
    let (high_water, retained_through) = clock_marks(&mut tx, workspace_id).await?;
    if position > high_water {
        return Err(TaskFailure::Cursor);
    }
    if position < retained_through {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    let rows: Vec<(
        i64,
        Uuid,
        String,
        String,
        Uuid,
        i64,
        OffsetDateTime,
        Value,
        Option<Uuid>,
        Option<Uuid>,
        Uuid,
        Option<Uuid>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT e.event_position, e.event_id, e.event_type, e.aggregate_type, e.aggregate_id,
                e.aggregate_version, e.occurred_at, e.payload, e.project_id, e.actor_principal_id,
                e.correlation_id, e.operation_id, e.session_id
         FROM aw.outbox_events e
         WHERE e.workspace_id = $1 AND e.project_id = $2 AND e.event_position > $3
           AND ($5 OR (e.aggregate_type <> 'recovery' AND e.event_type <> 'recovery.changed'))
           AND (
             (e.aggregate_type = 'task' AND e.aggregate_id = $4)
             OR (e.aggregate_type = 'lease' AND EXISTS (
                 SELECT 1 FROM aw.task_leases l
                 WHERE l.workspace_id = e.workspace_id AND l.lease_id = e.aggregate_id AND l.task_id = $4))
             OR (e.aggregate_type = 'checkpoint' AND EXISTS (
                 SELECT 1 FROM aw.checkpoints c
                 WHERE c.workspace_id = e.workspace_id AND c.checkpoint_id = e.aggregate_id AND c.task_id = $4))
             OR (e.aggregate_type = 'recovery' AND EXISTS (
                 SELECT 1 FROM aw.recovery_packages r
                 WHERE r.workspace_id = e.workspace_id AND r.recovery_package_id = e.aggregate_id
                   AND r.task_id = $4))
           )
         ORDER BY e.event_position
         LIMIT 50",
    )
    .bind(workspace_id)
    .bind(record.project_id)
    .bind(position)
    .bind(task_id)
    .bind(include_recovery)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    let truncated = rows.len() == 50;
    let mut events = Vec::with_capacity(rows.len());
    let mut last_position = position;
    for row in rows {
        let change = row
            .7
            .get("change")
            .and_then(Value::as_str)
            .filter(|change| matches!(*change, "created" | "updated" | "removed" | "invalidated"))
            .ok_or(TaskFailure::Unavailable)?;
        let mut event = json!({
            "event_id": row.1.to_string(),
            "schema_version": "1.0",
            "type": row.2,
            "workspace_id": workspace_id.to_string(),
            "occurred_at": format_ts(row.6),
            "aggregate": {
                "kind": row.3,
                "id": row.4.to_string(),
                "revision": row.5.to_string()
            },
            "payload": {"change": change},
            "correlation_id": row.10.to_string(),
        });
        if let Some(project_id) = row.8 {
            event["project_id"] = json!(project_id.to_string());
        }
        if let Some(actor_id) = row.9 {
            event["actor"] = actor_value(&mut tx, workspace_id, actor_id, row.12).await?;
        }
        if let Some(operation_id) = row.11 {
            event["operation_id"] = json!(operation_id.to_string());
        }
        events.push((row.0, event));
        last_position = row.0;
    }
    let resume_at = if truncated { last_position } else { high_water };
    let resume_cursor = encode_cursor(
        &command.cursor_key,
        workspace_id,
        access.principal_id,
        epoch,
        resume_at,
        task_id,
    )?;
    tx.commit().await.map_err(unavailable)?;
    Ok(EventBatch {
        project_id: record.project_id,
        after: position,
        through: resume_at,
        events,
        resume_cursor,
    })
}
