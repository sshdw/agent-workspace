//! PostgreSQL identity, ACL and registry adapters.

use aw_application::{
    access,
    identity::{
        AcceptInvite, BearerPrincipal, Bootstrap, BootstrapOutcome, IdentityError, IdentityStore,
        Login, MembershipRow, SessionOutcome, SessionRow, WorkspaceRow,
    },
    operation::{OperationKind, RECEIPT_DAYS},
    registry::{
        AgentRow, AgentSessionRow, CloseSession, DeregisterAgent, HeartbeatSession, RegistryStore,
        UpdateAgent,
    },
    task::{Proof, ProofClass, ReviewPolicy, TaskConflict, TaskFailure, TaskOutcome},
    workspace::{
        ArchiveGroup, ArchiveRepository, ConnectRepository, CreateGroup, CreateServicePrincipal,
        CreateWorkspace, CredentialRow, GrantRow, InvitationIssued, InvitationRow,
        IssuedCredential, MemberRow, ProjectRow, RevokeServicePrincipal, UpdateGroup, UpdateMember,
        UpdateProject, WorkspaceStore,
    },
};
use aw_domain::{
    identity::{
        Action, PrincipalKind, display_name, group_name, login_key, service_name, workspace_name,
    },
    registry::{self, LineageError},
    workspace::{self, Role},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    artifact::checked_reason,
    credential::{CredentialKind, OpaqueProof, PasswordRecord},
    mutate::{self, Mutation},
    outbox::{self, Audit, Fact, Receipt},
    task::{self, disclosure::action_list_only},
};

const DUMMY_PHC: &str = "$argon2id$v=19$m=65536,t=3,p=1$AAECAwQFBgcICQoLDA0ODw$z6dXR3xI0+8HdyeIHN9b7I7Nr7xUBs0qoRxPg3cVb/4";
const BOOTSTRAP_LOCK: i64 = 0x4157_4201;
const SESSION_IDLE: Duration = Duration::minutes(30);
const SESSION_ABSOLUTE: Duration = Duration::hours(12);
const INVITE_TTL: Duration = Duration::hours(24);
const TOKEN_MAX: Duration = Duration::days(30);
const GROUP_MEMBERS_MAX: usize = 100;

#[derive(Clone)]
pub struct IdentityAdapter {
    pool: PgPool,
}

impl IdentityAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn err_sql(_: sqlx::Error) -> IdentityError {
    IdentityError::Unavailable
}

fn new_id() -> Result<Uuid, IdentityError> {
    Ok(Uuid::new_v4())
}

fn bytes(id: Uuid) -> [u8; 16] {
    *id.as_bytes()
}

fn uuid_of(id: [u8; 16]) -> Uuid {
    Uuid::from_bytes(id)
}

pub(crate) fn ts(value: OffsetDateTime) -> String {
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

fn parse_time(value: &str) -> Result<OffsetDateTime, IdentityError> {
    OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|_| IdentityError::InvalidRequest)
}

fn scopes_json(scopes: &[String]) -> Value {
    json!({ "scopes": scopes })
}

fn validate_scopes(scopes: &[String]) -> Result<(), TaskFailure> {
    let well_formed = |scope: &String| {
        scope.len() <= 100
            && scope.starts_with(|c: char| c.is_ascii_lowercase())
            && scope
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
    };
    let mut seen = std::collections::HashSet::with_capacity(scopes.len());
    if scopes.len() <= 100
        && scopes
            .iter()
            .all(|scope| well_formed(scope) && seen.insert(scope.as_str()))
    {
        Ok(())
    } else {
        Err(TaskFailure::InvalidRequest)
    }
}

/// A human may mint a credential only for their own principal or an agent they own.
fn may_issue_for(actor: Uuid, principal_id: Uuid, kind: &str, owner: Option<Uuid>) -> bool {
    principal_id == actor || (kind == "agent" && owner == Some(actor))
}

/// Cut a credential to the lifetime of the agent it is for. An agent that may no
/// longer act reads as unknown, like a disabled principal.
async fn within_lifetime(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: [u8; 16],
    agent_id: [u8; 16],
    expires: OffsetDateTime,
) -> Result<OffsetDateTime, IdentityError> {
    let agent = task::live_agent(tx, uuid_of(workspace_id), uuid_of(agent_id))
        .await
        .map_err(err_sql)?
        .ok_or(IdentityError::NotFound)?;
    Ok(agent.until.map_or(expires, |until| until.min(expires)))
}

fn read_scopes(value: Value) -> Vec<String> {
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

async fn now(tx: &mut Transaction<'_, Postgres>) -> Result<OffsetDateTime, IdentityError> {
    sqlx::query_scalar("SELECT pg_catalog.now()")
        .fetch_one(&mut **tx)
        .await
        .map_err(err_sql)
}

async fn hash_password(password: String) -> Result<PasswordRecord, IdentityError> {
    tokio::task::spawn_blocking(move || PasswordRecord::hash(&password))
        .await
        .map_err(|_| IdentityError::Unavailable)?
        .map_err(|error| match error {
            crate::credential::CredentialError::InvalidPassword => IdentityError::InvalidRequest,
            crate::credential::CredentialError::Unavailable => IdentityError::Unavailable,
            _ => IdentityError::InvalidRequest,
        })
}

async fn verify_password(record: PasswordRecord, password: String) -> Result<bool, IdentityError> {
    tokio::task::spawn_blocking(move || record.verify(&password))
        .await
        .map_err(|_| IdentityError::Unavailable)?
        .map_err(|error| match error {
            crate::credential::CredentialError::InvalidPassword => IdentityError::InvalidCredential,
            crate::credential::CredentialError::Unavailable => IdentityError::Unavailable,
            _ => IdentityError::InvalidCredential,
        })
}

async fn dummy_verify(password: String) -> Result<(), IdentityError> {
    let dummy = PasswordRecord::from_storage(DUMMY_PHC).map_err(|_| IdentityError::Unavailable)?;
    let _ = verify_password(dummy, password).await;
    Ok(())
}

fn new_proof(kind: CredentialKind) -> Result<OpaqueProof, IdentityError> {
    OpaqueProof::generate(kind).map_err(|_| IdentityError::Unavailable)
}

async fn insert_session(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    display_name: &str,
    principal_id: Uuid,
    at: OffsetDateTime,
) -> Result<SessionOutcome, IdentityError> {
    let session_id = new_id()?;
    let secret = new_proof(CredentialKind::WebSession)?;
    let digest = secret.digest();
    let expires = at + SESSION_ABSOLUTE;
    let idle = at + SESSION_IDLE;
    sqlx::query(
        "INSERT INTO aw.web_sessions (
            web_session_id, user_id, secret_hash, created_at, expires_at, idle_expires_at, password_verified_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $4)",
    )
    .bind(session_id)
    .bind(user_id)
    .bind(digest.as_storage_bytes().as_slice())
    .bind(at)
    .bind(expires)
    .bind(idle)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    Ok(SessionOutcome {
        session: SessionRow {
            user_id: bytes(user_id),
            web_session_id: bytes(session_id),
            display_name: display_name.to_owned(),
            idle_expires_at: ts(idle),
            principal_id: bytes(principal_id),
        },
        cookie: secret
            .web_session_cookie()
            .map_err(|_| IdentityError::Unavailable)?,
        proof_hex: secret.encode(),
    })
}

async fn bump_authz(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
) -> Result<(), IdentityError> {
    sqlx::query(
        "UPDATE aw.workspace_clocks SET authz_epoch = authz_epoch + 1 WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    Ok(())
}

/// A set: the order carries no meaning, and a repeated ID is an error.
fn member_set(ids: Vec<[u8; 16]>) -> Result<Vec<Uuid>, TaskFailure> {
    let mut members: Vec<Uuid> = ids.into_iter().map(uuid_of).collect();
    members.sort_unstable();
    if members.len() > GROUP_MEMBERS_MAX || members.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(members)
}

/// Whom the caller may add to a group.
///
/// Agents follow the row predicate of `getAgent`: a guessed ID must not reveal
/// another member's agent. The owner is the caller, so a current member.
async fn require_members(
    tx: &mut Transaction<'_, Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    members: &[Uuid],
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.principals p
         WHERE p.workspace_id = $1 AND p.principal_id = ANY($2) AND p.disabled_at IS NULL
           AND CASE p.kind
             WHEN 'human' THEN EXISTS (
                SELECT 1 FROM aw.memberships m
                JOIN aw.human_users u ON u.user_id = m.user_id
                WHERE m.workspace_id = p.workspace_id AND m.principal_id = p.principal_id
                  AND m.removed_at IS NULL AND u.disabled_at IS NULL)
             WHEN 'agent' THEN $3 AND p.owner_principal_id = $4 AND EXISTS (
                SELECT 1 FROM aw.agents a
                WHERE a.workspace_id = p.workspace_id AND a.agent_id = p.principal_id
                  AND a.parent_agent_id IS NULL AND a.lifecycle = 'active'
                  AND (a.lifetime_ends_at IS NULL OR a.lifetime_ends_at > $5))
             ELSE p.kind = 'service'
           END",
    )
    .bind(workspace_id)
    .bind(members)
    .bind(access.allows(Action::AgentsRead))
    .bind(access.principal_id)
    .bind(at)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    if usize::try_from(current) != Ok(members.len()) {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    Ok(())
}

async fn add_members(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    group_id: Uuid,
    members: &[Uuid],
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "INSERT INTO aw.workspace_group_members (workspace_id, group_id, principal_id, added_at)
         SELECT $1, $2, member, $4 FROM unnest($3::uuid[]) AS member",
    )
    .bind(workspace_id)
    .bind(group_id)
    .bind(members)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

/// Locks a live group at the revision the caller saw, and returns its name. An unknown
/// and an archived group are one and the same failure.
async fn lock_group(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    group_id: Uuid,
    expected_revision: i64,
) -> Result<String, TaskFailure> {
    let (name, revision): (String, i64) = sqlx::query_as(
        "SELECT name, revision FROM aw.workspace_groups
         WHERE workspace_id = $1 AND group_id = $2 AND archived_at IS NULL FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(group_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    if revision != expected_revision {
        return Err(TaskFailure::Conflict(TaskConflict::Revision));
    }
    Ok(name)
}

async fn lock_clock(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
) -> Result<(), IdentityError> {
    sqlx::query("SELECT workspace_id FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
        .bind(workspace_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(err_sql)?
        .ok_or(IdentityError::NotFound)?;
    Ok(())
}

fn err_access(error: TaskFailure) -> IdentityError {
    match error {
        TaskFailure::InvalidCredential => IdentityError::InvalidCredential,
        TaskFailure::PermissionDenied => IdentityError::PermissionDenied,
        TaskFailure::NotFound => IdentityError::NotFound,
        _ => IdentityError::Unavailable,
    }
}

/// Begin a workspace mutation: authenticate the caller again under the workspace
/// clock and authorize `action` on what is committed by then. Locks are taken in the
/// order of `task::begin`: account and browser session, then clock, then bearer token.
async fn begin_as(
    pool: &PgPool,
    proof: &Proof,
    workspace_id: Uuid,
    kind: PrincipalKind,
    action: Action,
) -> Result<(Transaction<'static, Postgres>, task::Access, OffsetDateTime), IdentityError> {
    let (tx, access, at, _) = task::begin(pool, proof, workspace_id, true)
        .await
        .map_err(err_access)?;
    if access.kind != kind || !access.allows(action) {
        return Err(IdentityError::PermissionDenied);
    }
    Ok((tx, access, at))
}

/// Current authority over the grants of one project.
struct GrantAuthority {
    actor: Uuid,
    role: Role,
    /// Deadline of an admin's own designation, and so of whatever they issue.
    until: Option<OffsetDateTime>,
}

/// Begin a grant write and require a workspace owner, or an admin designated on
/// exactly this project by their own live, direct `projects.manage` grant. Everyone
/// else sees an unknown project.
async fn grant_authority(
    pool: &PgPool,
    proof: &Proof,
    workspace_id: Uuid,
    project_id: Uuid,
) -> Result<
    (
        Transaction<'static, Postgres>,
        OffsetDateTime,
        GrantAuthority,
    ),
    IdentityError,
> {
    let (mut tx, access, at) = begin_as(
        pool,
        proof,
        workspace_id,
        PrincipalKind::Human,
        Action::ProjectsManage,
    )
    .await?;
    let role = access.role.ok_or(IdentityError::PermissionDenied)?;
    let until = if role == Role::Owner {
        sqlx::query("SELECT 1 FROM aw.projects WHERE workspace_id = $1 AND project_id = $2")
            .bind(workspace_id)
            .bind(project_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(err_sql)?
            .ok_or(IdentityError::NotFound)?;
        None
    } else {
        let grants: Vec<(sqlx::types::Json<Value>, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT permission_scope, expires_at FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3
               AND parent_grant_id IS NULL AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > $4)",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(at)
        .fetch_all(&mut *tx)
        .await
        .map_err(err_sql)?;
        grants
            .into_iter()
            .filter(|(scope, _)| {
                action_list_only(&scope.0)
                    && read_scopes(scope.0.clone())
                        .iter()
                        .any(|scope| scope == Action::ProjectsManage.scope())
            })
            .map(|(_, expires)| expires)
            .max_by_key(|expires| (expires.is_none(), *expires))
            .ok_or(IdentityError::NotFound)?
    };
    Ok((
        tx,
        at,
        GrantAuthority {
            actor: access.principal_id,
            role,
            until,
        },
    ))
}

fn checked_description(value: &str) -> Result<&str, TaskFailure> {
    let len = value.chars().count();
    if value.is_empty() || len > 16000 || value.contains('\0') {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(value)
    }
}

fn checked_remote_url(value: &str) -> Result<&str, TaskFailure> {
    if value.len() > 2048
        || value.len() <= "https://".len()
        || !value.starts_with("https://")
        || value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(value)
    }
}

fn checked_review_policy(policy: &ReviewPolicy) -> Result<(), TaskFailure> {
    if policy.allowed_reviewer_kinds.len() > 3 || policy.required_check_ids.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut kinds = policy.allowed_reviewer_kinds.clone();
    kinds.sort();
    kinds.dedup();
    if kinds.len() != policy.allowed_reviewer_kinds.len()
        || policy
            .allowed_reviewer_kinds
            .iter()
            .any(|kind| !matches!(kind.as_str(), "human" | "agent" | "ci"))
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut checks = policy.required_check_ids.clone();
    checks.sort();
    checks.dedup();
    if checks.len() != policy.required_check_ids.len()
        || policy
            .required_check_ids
            .iter()
            .any(|check| aw_domain::task::capability_id(check).is_err())
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

fn policy_object(policy: &Value) -> Result<&serde_json::Map<String, Value>, TaskFailure> {
    policy.as_object().ok_or(TaskFailure::Unavailable)
}

fn project_document(
    id: Uuid,
    name: String,
    revision: i64,
    created_at: OffsetDateTime,
    visibility: String,
    policy: &Value,
    description: Option<String>,
) -> Result<Value, TaskFailure> {
    let policy = policy_object(policy)?;
    let bool_field = |field: &str| -> Result<bool, TaskFailure> {
        match policy.get(field) {
            None => Ok(false),
            Some(value) => value.as_bool().ok_or(TaskFailure::Unavailable),
        }
    };
    let list_field =
        |field: &str, max: usize, valid: fn(&str) -> bool| -> Result<Vec<&str>, TaskFailure> {
            let Some(value) = policy.get(field) else {
                return Ok(vec![]);
            };
            let list = value
                .as_array()
                .filter(|items| items.len() <= max)
                .ok_or(TaskFailure::Unavailable)?;
            let mut result = Vec::new();
            for item in list {
                let text = item
                    .as_str()
                    .filter(|text| valid(text))
                    .ok_or(TaskFailure::Unavailable)?;
                if result.contains(&text) {
                    return Err(TaskFailure::Unavailable);
                }
                result.push(text);
            }
            Ok(result)
        };
    let mut body = json!({
        "project_id": id,
        "name": name,
        "revision": revision.to_string(),
        "created_at": ts(created_at),
        "visibility": visibility,
        "review_policy": {
            "require_review": bool_field("require_review")?,
            "critical": bool_field("critical")?,
            "allowed_reviewer_kinds": list_field("allowed_reviewer_kinds", 3, |kind| {
                matches!(kind, "human" | "agent" | "ci")
            })?,
            "required_check_ids": list_field("required_check_ids", 100, |check| {
                aw_domain::task::capability_id(check).is_ok()
            })?,
        }
    });
    if let Some(description) = description {
        checked_description(&description).map_err(|_| TaskFailure::Unavailable)?;
        body["description"] = json!(description);
    }
    if let Some(flag) = policy.get("allow_cross_project_dependencies") {
        body["allow_cross_project_dependencies"] =
            json!(flag.as_bool().ok_or(TaskFailure::Unavailable)?);
    }
    Ok(body)
}

fn repository_document(
    repository_id: Uuid,
    project_id: Uuid,
    name: String,
    revision: i64,
    archived: bool,
    remote_url: Option<String>,
) -> Value {
    let mut body = json!({
        "repository_id": repository_id,
        "project_id": project_id,
        "name": name,
        "revision": revision.to_string(),
        "status": if archived { "archived" } else { "active" },
    });
    if let Some(remote_url) = remote_url.filter(|url| url.starts_with("https://")) {
        body["remote_url"] = json!(remote_url);
    }
    body
}

/// Owner, or an admin with a live direct `projects.manage` grant on this project.
/// Callers who cannot manage the project see `NotFound` when the project is hidden.
async fn project_manage(
    pool: &PgPool,
    proof: &Proof,
    workspace_id: Uuid,
    project_id: Uuid,
) -> Result<(Transaction<'static, Postgres>, task::Access, OffsetDateTime), TaskFailure> {
    let (mut tx, access, at, _) = task::begin(pool, proof, workspace_id, true).await?;
    if access.kind != PrincipalKind::Human || !access.allows(Action::ProjectsManage) {
        return Err(TaskFailure::PermissionDenied);
    }
    let exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM aw.projects
         WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL",
    )
    .bind(workspace_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(task::unavailable)?;
    if exists.is_none() {
        return Err(TaskFailure::NotFound);
    }
    if access.role != Some(Role::Owner) {
        let grants: Vec<(sqlx::types::Json<Value>, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT permission_scope, expires_at FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3
               AND parent_grant_id IS NULL AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > $4)",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(at)
        .fetch_all(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let designated = grants.into_iter().any(|(scope, _)| {
            action_list_only(&scope.0)
                && read_scopes(scope.0)
                    .iter()
                    .any(|scope| scope == Action::ProjectsManage.scope())
        });
        if !designated {
            return Err(TaskFailure::NotFound);
        }
    }
    Ok((tx, access, at))
}

/// Refuse a grant that a designated admin has to leave to an owner.
async fn require_delegable(
    tx: &mut Transaction<'_, Postgres>,
    authority: &GrantAuthority,
    workspace_id: Uuid,
    beneficiary: Uuid,
    scopes: &[String],
) -> Result<(), IdentityError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM aw.memberships
         WHERE workspace_id = $1 AND principal_id = $2 AND removed_at IS NULL",
    )
    .bind(workspace_id)
    .bind(beneficiary)
    .fetch_optional(&mut **tx)
    .await
    .map_err(err_sql)?;
    if authority
        .role
        .may_delegate(role.as_deref().and_then(Role::parse), scopes)
    {
        Ok(())
    } else {
        Err(IdentityError::PermissionDenied)
    }
}

async fn create_owned_workspace(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    display: &str,
    name: &str,
    at: OffsetDateTime,
) -> Result<(Uuid, Uuid, i64), IdentityError> {
    let workspace_id = new_id()?;
    let principal_id = new_id()?;
    let history = new_id()?;
    sqlx::query(
        "INSERT INTO aw.workspaces (workspace_id, name, revision, created_at) VALUES ($1, $2, 1, $3)",
    )
    .bind(workspace_id)
    .bind(name)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    sqlx::query(
        "INSERT INTO aw.workspace_clocks (workspace_id, high_water, retained_through, authz_epoch, history_epoch)
         VALUES ($1, 0, 0, 0, $2)",
    )
    .bind(workspace_id)
    .bind(history)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    sqlx::query(
        "INSERT INTO aw.principals (workspace_id, principal_id, kind, user_id, created_at)
         VALUES ($1, $2, 'human', $3, $4)",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .bind(user_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    sqlx::query(
        "INSERT INTO aw.memberships (workspace_id, principal_id, user_id, role, revision, joined_at)
         VALUES ($1, $2, $3, 'owner', 1, $4)",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .bind(user_id)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    let _ = display;
    Ok((workspace_id, principal_id, 1))
}

struct CreationReceipt {
    fingerprint: Vec<u8>,
    /// The created workspace and its current revision.
    workspace: Option<(Uuid, i64)>,
    succeeded: bool,
    status: Option<i32>,
    body: Option<Value>,
    completed_at: OffsetDateTime,
    expired: bool,
}

/// The receipt that `account` holds for `operation_id`. A caller who may no longer
/// read the created workspace is refused before anything about the receipt is told.
async fn creation_receipt(
    tx: &mut Transaction<'_, Postgres>,
    proof: &Proof,
    account: Uuid,
    operation_id: Uuid,
    mut at: OffsetDateTime,
) -> Result<Option<CreationReceipt>, TaskFailure> {
    type Row = (
        Vec<u8>,
        Option<Uuid>,
        String,
        Option<i32>,
        Option<Value>,
        OffsetDateTime,
        OffsetDateTime,
        Option<OffsetDateTime>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT request_fingerprint, workspace_id, outcome, response_status, response_body,
                completed_at, result_expires_at, compacted_at
         FROM aw.workspace_creation_operations WHERE user_id = $1 AND operation_id = $2",
    )
    .bind(account)
    .bind(operation_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((fingerprint, workspace_id, outcome, status, body, completed_at, expires, compacted)) =
        row
    else {
        return Ok(None);
    };
    let mut workspace = None;
    if let Some(workspace_id) = workspace_id {
        let (decided, revision) = task::authorize_workspace(tx, proof, workspace_id).await?;
        at = decided;
        workspace = Some((workspace_id, revision));
    }
    Ok(Some(CreationReceipt {
        fingerprint,
        workspace,
        succeeded: outcome == "succeeded",
        status,
        body,
        completed_at,
        expired: compacted.is_some() || expires <= at,
    }))
}

async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Option<Uuid>,
    action: &str,
    result: &str,
    at: OffsetDateTime,
) -> Result<(), IdentityError> {
    sqlx::query(
        "INSERT INTO aw.identity_audit_records (audit_id, user_id, correlation_id, action, result, occurred_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(new_id()?)
    .bind(user_id)
    .bind(new_id()?)
    .bind(action)
    .bind(result)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(err_sql)?;
    Ok(())
}

async fn load_session(
    pool: &PgPool,
    proof_hex: &str,
    bump_idle: bool,
) -> Result<SessionRow, IdentityError> {
    let proof = OpaqueProof::parse(CredentialKind::WebSession, proof_hex)
        .map_err(|_| IdentityError::InvalidCredential)?;
    let digest = proof.digest();
    let mut tx = pool.begin().await.map_err(err_sql)?;
    let row: Option<(Uuid, Uuid, String, OffsetDateTime, OffsetDateTime, OffsetDateTime)> = sqlx::query_as(
        "SELECT s.web_session_id, s.user_id, u.display_name, s.expires_at, s.idle_expires_at, s.created_at
         FROM aw.web_sessions s
         JOIN aw.human_users u ON u.user_id = s.user_id
         WHERE s.secret_hash = $1
           AND s.revoked_at IS NULL
           AND u.disabled_at IS NULL
         FOR UPDATE OF s",
    )
    .bind(digest.as_storage_bytes().as_slice())
    .fetch_optional(&mut *tx)
    .await
    .map_err(err_sql)?;
    let Some((session_id, user_id, display, expires, idle, _)) = row else {
        return Err(IdentityError::InvalidCredential);
    };
    let at = now(&mut tx).await?;
    if expires <= at || idle <= at {
        return Err(IdentityError::InvalidCredential);
    }
    let idle = if bump_idle {
        let next = core::cmp::min(expires, at + SESSION_IDLE);
        sqlx::query("UPDATE aw.web_sessions SET idle_expires_at = $2 WHERE web_session_id = $1")
            .bind(session_id)
            .bind(next)
            .execute(&mut *tx)
            .await
            .map_err(err_sql)?;
        next
    } else {
        idle
    };
    tx.commit().await.map_err(err_sql)?;
    Ok(SessionRow {
        user_id: bytes(user_id),
        web_session_id: bytes(session_id),
        display_name: display,
        idle_expires_at: ts(idle),
        principal_id: bytes(user_id),
    })
}

impl IdentityStore for IdentityAdapter {
    async fn bootstrap(&self, command: Bootstrap) -> Result<BootstrapOutcome, IdentityError> {
        let login = login_key(&command.login_key).map_err(|_| IdentityError::InvalidRequest)?;
        let display = display_name(&command.display_name)
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let ws_name = workspace_name(&command.workspace_name)
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let record = hash_password(command.password).await?;
        let mut tx = self.pool.begin().await.map_err(err_sql)?;
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock($1)")
            .bind(BOOTSTRAP_LOCK)
            .execute(&mut *tx)
            .await
            .map_err(err_sql)?;
        let taken: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM aw.human_users)")
            .fetch_one(&mut *tx)
            .await
            .map_err(err_sql)?;
        if taken {
            let at = now(&mut tx).await?;
            audit(&mut tx, None, "bootstrap", "conflict", at).await?;
            tx.commit().await.map_err(err_sql)?;
            return Err(IdentityError::Conflict);
        }
        let at = now(&mut tx).await?;
        let user_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.human_users (user_id, login_key, display_name, password_verifier, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(user_id)
        .bind(&login)
        .bind(&display)
        .bind(record.as_storage_str())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        let (workspace_id, principal_id, revision) =
            create_owned_workspace(&mut tx, user_id, &display, &ws_name, at).await?;
        sqlx::query(
            "INSERT INTO aw.workspace_creation_operations (
                user_id, operation_id, request_fingerprint, workspace_id, creator_principal_id,
                outcome, response_status, response_body, completed_at, result_expires_at
             ) VALUES ($1, $2, $3, $4, $5, 'succeeded', 201, '{}'::jsonb, $6, $7)",
        )
        .bind(user_id)
        .bind(new_id()?)
        .bind(&[0u8; 32][..])
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .bind(at + Duration::days(7))
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        let session = insert_session(&mut tx, user_id, &display, principal_id, at).await?;
        audit(&mut tx, Some(user_id), "bootstrap", "succeeded", at).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(BootstrapOutcome {
            session,
            workspace: WorkspaceRow {
                workspace_id: bytes(workspace_id),
                name: ws_name,
                revision,
                role: "owner",
                created_at: ts(at),
            },
        })
    }

    async fn login(&self, command: Login) -> Result<SessionOutcome, IdentityError> {
        let login = login_key(&command.login_key).map_err(|_| IdentityError::InvalidCredential)?;
        let mut tx = self.pool.begin().await.map_err(err_sql)?;
        let row: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
            "SELECT user_id, display_name, password_verifier FROM aw.human_users
             WHERE login_key = $1 AND disabled_at IS NULL
             FOR UPDATE",
        )
        .bind(&login)
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let password = command.password;
        let Some((user_id, display, verifier)) = row else {
            dummy_verify(password).await?;
            return Err(IdentityError::InvalidCredential);
        };
        let Some(verifier) = verifier else {
            dummy_verify(password).await?;
            return Err(IdentityError::InvalidCredential);
        };
        let record =
            PasswordRecord::from_storage(&verifier).map_err(|_| IdentityError::Unavailable)?;
        if !verify_password(record, password).await? {
            return Err(IdentityError::InvalidCredential);
        }
        let at = now(&mut tx).await?;
        let session = insert_session(&mut tx, user_id, &display, user_id, at).await?;
        audit(&mut tx, Some(user_id), "login", "succeeded", at).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(session)
    }

    async fn session(&self, proof_hex: &str) -> Result<SessionRow, IdentityError> {
        load_session(&self.pool, proof_hex, true).await
    }

    async fn refresh(&self, proof_hex: &str) -> Result<SessionOutcome, IdentityError> {
        let proof = OpaqueProof::parse(CredentialKind::WebSession, proof_hex)
            .map_err(|_| IdentityError::InvalidCredential)?;
        let digest = proof.digest();
        let mut tx = self.pool.begin().await.map_err(err_sql)?;
        let row: Option<(Uuid, Uuid, String, OffsetDateTime)> = sqlx::query_as(
            "SELECT s.web_session_id, s.user_id, u.display_name, s.expires_at
             FROM aw.web_sessions s
             JOIN aw.human_users u ON u.user_id = s.user_id
             WHERE s.secret_hash = $1 AND s.revoked_at IS NULL AND u.disabled_at IS NULL
             FOR UPDATE OF s",
        )
        .bind(digest.as_storage_bytes().as_slice())
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((session_id, user_id, display, expires)) = row else {
            return Err(IdentityError::InvalidCredential);
        };
        let at = now(&mut tx).await?;
        if expires <= at {
            return Err(IdentityError::InvalidCredential);
        }
        let replacement = crate::credential::OpaqueProof::generate(CredentialKind::WebSession)
            .map_err(|_| IdentityError::Unavailable)?;
        let idle = core::cmp::min(expires, at + SESSION_IDLE);
        sqlx::query(
            "UPDATE aw.web_sessions SET secret_hash = $2, idle_expires_at = $3 WHERE web_session_id = $1",
        )
        .bind(session_id)
        .bind(replacement.digest().as_storage_bytes().as_slice())
        .bind(idle)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(SessionOutcome {
            session: SessionRow {
                user_id: bytes(user_id),
                web_session_id: bytes(session_id),
                display_name: display,
                idle_expires_at: ts(idle),
                principal_id: bytes(user_id),
            },
            cookie: replacement
                .web_session_cookie()
                .map_err(|_| IdentityError::Unavailable)?,
            proof_hex: replacement.encode(),
        })
    }

    async fn logout(&self, proof_hex: &str) -> Result<(), IdentityError> {
        let proof = OpaqueProof::parse(CredentialKind::WebSession, proof_hex)
            .map_err(|_| IdentityError::InvalidCredential)?;
        let digest = proof.digest();
        let mut tx = self.pool.begin().await.map_err(err_sql)?;
        let at = now(&mut tx).await?;
        let updated = sqlx::query(
            "UPDATE aw.web_sessions SET revoked_at = $2
             WHERE secret_hash = $1 AND revoked_at IS NULL AND expires_at > $2",
        )
        .bind(digest.as_storage_bytes().as_slice())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        if updated.rows_affected() == 0 {
            return Err(IdentityError::InvalidCredential);
        }
        tx.commit().await.map_err(err_sql)?;
        Ok(())
    }

    async fn accept_invitation(
        &self,
        command: AcceptInvite,
    ) -> Result<BootstrapOutcome, IdentityError> {
        let proof = OpaqueProof::parse(CredentialKind::Invitation, &command.invite_secret)
            .map_err(|_| IdentityError::InvalidCredential)?;
        let digest = proof.digest();
        let password = command
            .password
            .clone()
            .ok_or(IdentityError::InvalidRequest)?;
        let login = login_key(command.login_key.as_deref().unwrap_or(""))
            .map_err(|_| IdentityError::InvalidRequest)?;
        let display = display_name(command.display_name.as_deref().unwrap_or(""))
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let record = hash_password(password).await?;
        let mut tx = self.pool.begin().await.map_err(err_sql)?;
        // The clock comes before any row lock, as in every management command, so the
        // invitation and its issuer are read after a concurrent revocation commits.
        let workspace_id: Option<Uuid> =
            sqlx::query_scalar("SELECT workspace_id FROM aw.invitations WHERE secret_hash = $1")
                .bind(digest.as_storage_bytes().as_slice())
                .fetch_optional(&mut *tx)
                .await
                .map_err(err_sql)?;
        let workspace_id = workspace_id.ok_or(IdentityError::InvalidCredential)?;
        lock_clock(&mut tx, workspace_id).await?;
        let invite: Option<(Uuid, Uuid, String, OffsetDateTime, Option<String>)> = sqlx::query_as(
            "SELECT invitation_id, issued_by_principal_id, role, expires_at, recipient_login_key
             FROM aw.invitations
             WHERE secret_hash = $1 AND revoked_at IS NULL AND accepted_at IS NULL
             FOR UPDATE",
        )
        .bind(digest.as_storage_bytes().as_slice())
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((invitation_id, issuer, role, expires, intended)) = invite else {
            return Err(IdentityError::InvalidCredential);
        };
        let at = now(&mut tx).await?;
        if expires <= at {
            return Err(IdentityError::InvalidCredential);
        }
        if let Some(intended) = intended.as_deref()
            && intended != login
        {
            return Err(IdentityError::InvalidCredential);
        }
        // An invitation carries its issuer's current authority, not the authority
        // held when it was issued.
        let issuer_role: Option<String> = sqlx::query_scalar(
            "SELECT m.role FROM aw.memberships m
             JOIN aw.human_users u ON u.user_id = m.user_id
             WHERE m.workspace_id = $1 AND m.principal_id = $2
               AND m.removed_at IS NULL AND u.disabled_at IS NULL",
        )
        .bind(workspace_id)
        .bind(issuer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let issuer_role = issuer_role.as_deref().and_then(Role::parse);
        if !issuer_role
            .zip(Role::parse(&role))
            .is_some_and(|(issuer, invited)| issuer.may_invite(invited))
        {
            return Err(IdentityError::InvalidCredential);
        }
        let user_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.human_users (user_id, login_key, display_name, password_verifier, created_at)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(user_id)
        .bind(&login)
        .bind(&display)
        .bind(record.as_storage_str())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(|_| IdentityError::Conflict)?;
        let principal_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.principals (workspace_id, principal_id, kind, user_id, created_at)
             VALUES ($1, $2, 'human', $3, $4)",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(user_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "INSERT INTO aw.memberships (workspace_id, principal_id, user_id, role, revision, joined_at)
             VALUES ($1, $2, $3, $4, 1, $5)",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(user_id)
        .bind(&role)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "UPDATE aw.invitations SET accepted_at = $2, accepted_by_principal_id = $3
             WHERE workspace_id = $4 AND invitation_id = $1",
        )
        .bind(invitation_id)
        .bind(at)
        .bind(principal_id)
        .bind(workspace_id)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, workspace_id).await?;
        let session = insert_session(&mut tx, user_id, &display, principal_id, at).await?;
        let name: String =
            sqlx::query_scalar("SELECT name FROM aw.workspaces WHERE workspace_id = $1")
                .bind(workspace_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(err_sql)?;
        let created_at: OffsetDateTime =
            sqlx::query_scalar("SELECT created_at FROM aw.workspaces WHERE workspace_id = $1")
                .bind(workspace_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(err_sql)?;
        audit(&mut tx, Some(user_id), "invitation.accept", "succeeded", at).await?;
        tx.commit().await.map_err(err_sql)?;
        let role_static = match role.as_str() {
            "owner" => "owner",
            "admin" => "admin",
            "viewer" => "viewer",
            _ => "member",
        };
        Ok(BootstrapOutcome {
            session,
            workspace: WorkspaceRow {
                workspace_id: bytes(workspace_id),
                name,
                revision: 1,
                role: role_static,
                created_at: ts(created_at),
            },
        })
    }

    async fn resolve_bearer(&self, proof_hex: &str) -> Result<BearerPrincipal, IdentityError> {
        let proof = OpaqueProof::parse(CredentialKind::Bearer, proof_hex)
            .map_err(|_| IdentityError::InvalidCredential)?;
        let digest = proof.digest();
        type BearerRow = (
            Uuid,
            Uuid,
            Uuid,
            sqlx::types::Json<Value>,
            String,
            Option<Uuid>,
            Option<Uuid>,
        );
        // The human behind the token, for an agent its owner, must be an enabled account
        // and an active member. A service principal has neither.
        let row: Option<BearerRow> = sqlx::query_as(
            "SELECT t.workspace_id, t.api_token_id, t.principal_id, t.permission_ceiling, p.kind, p.user_id,
                    p.owner_principal_id
             FROM aw.api_tokens t
             JOIN aw.principals p ON p.workspace_id = t.workspace_id AND p.principal_id = t.principal_id
             WHERE t.secret_hash = $1
               AND t.revoked_at IS NULL
               AND t.expires_at > pg_catalog.now()
               AND p.disabled_at IS NULL
               AND (p.kind = 'service' OR EXISTS (
                    SELECT 1 FROM aw.memberships m
                    JOIN aw.human_users u ON u.user_id = m.user_id
                    WHERE m.workspace_id = p.workspace_id
                      AND m.principal_id = COALESCE(p.owner_principal_id, p.principal_id)
                      AND m.removed_at IS NULL AND u.disabled_at IS NULL))",
        )
        .bind(digest.as_storage_bytes().as_slice())
        .fetch_optional(&self.pool)
        .await
        .map_err(err_sql)?;
        let Some((workspace_id, token_id, principal_id, ceiling, kind, user_id, owner)) = row
        else {
            return Err(IdentityError::InvalidCredential);
        };
        let mut scopes = read_scopes(ceiling.0);
        if kind == "agent" {
            let agent_ceiling: Option<Value> = sqlx::query_scalar(
                "SELECT permission_ceiling FROM aw.agents
                 WHERE workspace_id = $1 AND agent_id = $2",
            )
            .bind(workspace_id)
            .bind(principal_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(err_sql)?
            .flatten();
            if let Some(value) = agent_ceiling {
                let allowed = read_scopes(value);
                scopes.retain(|scope| allowed.iter().any(|item| item == scope));
            }
        }
        Ok(BearerPrincipal {
            workspace_id: bytes(workspace_id),
            principal_id: bytes(principal_id),
            token_id: bytes(token_id),
            kind,
            user_id: user_id.map(bytes),
            owner_principal_id: owner.map(bytes),
            scopes,
        })
    }

    async fn membership(
        &self,
        user_id: [u8; 16],
        workspace_id: [u8; 16],
    ) -> Result<MembershipRow, IdentityError> {
        let row: Option<(Uuid, String, i64)> = sqlx::query_as(
            "SELECT principal_id, role, revision FROM aw.memberships
             WHERE workspace_id = $1 AND user_id = $2 AND removed_at IS NULL",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(user_id))
        .fetch_optional(&self.pool)
        .await
        .map_err(err_sql)?;
        let Some((principal_id, role, revision)) = row else {
            return Err(IdentityError::NotFound);
        };
        Ok(MembershipRow {
            principal_id: bytes(principal_id),
            role,
            revision,
        })
    }
}

impl WorkspaceStore for IdentityAdapter {
    async fn create_workspace(&self, command: CreateWorkspace) -> Result<TaskOutcome, TaskFailure> {
        let name = workspace_name(&command.name).map_err(|_| TaskFailure::InvalidRequest)?;
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::CreateWorkspace.as_str(),
            &json!({ "name": name }),
        )?;
        let (mut tx, account, at) = task::begin_account(&self.pool, &command.proof, true).await?;
        // The contract gives this operation no 404, so a lost workspace is a denial.
        let prior = creation_receipt(&mut tx, &command.proof, account, operation_id, at)
            .await
            .map_err(|error| match error {
                TaskFailure::NotFound => TaskFailure::PermissionDenied,
                other => other,
            })?;
        if let Some(prior) = prior {
            if !task::same_bytes(&prior.fingerprint, &digest) {
                return Err(TaskFailure::Conflict(TaskConflict::Idempotency));
            }
            let (false, Some(status), Some(body)) = (prior.expired, prior.status, prior.body)
            else {
                return Err(TaskFailure::Gone("idempotency_expired"));
            };
            let outcome = TaskOutcome {
                status: u16::try_from(status).map_err(|_| TaskFailure::Unavailable)?,
                body_json: body.to_string(),
                replay: true,
            };
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(outcome);
        }
        let (workspace_id, principal_id, revision) =
            create_owned_workspace(&mut tx, account, "", name, at)
                .await
                .map_err(|_| TaskFailure::Unavailable)?;
        let body = json!({
            "workspace_id": workspace_id,
            "name": name,
            "revision": revision.to_string(),
            "role": "owner",
            "created_at": ts(at),
        });
        sqlx::query(
            "INSERT INTO aw.workspace_creation_operations (
                user_id, operation_id, request_fingerprint, workspace_id, creator_principal_id,
                outcome, response_status, response_body, completed_at, result_expires_at
             ) VALUES ($1, $2, $3, $4, $5, 'succeeded', 201, $6, $7, $8)",
        )
        .bind(account)
        .bind(operation_id)
        .bind(digest.as_slice())
        .bind(workspace_id)
        .bind(principal_id)
        .bind(&body)
        .bind(at)
        .bind(at + Duration::days(RECEIPT_DAYS))
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 201,
            body_json: body.to_string(),
            replay: false,
        })
    }

    async fn workspace_creation(
        &self,
        proof: Proof,
        operation_id: [u8; 16],
    ) -> Result<TaskOutcome, TaskFailure> {
        let operation_id = uuid_of(operation_id);
        // A creation in progress holds the account, so this waits for its outcome and
        // never has a pending one to report.
        let (mut tx, account, at) = task::begin_account(&self.pool, &proof, false).await?;
        let receipt = creation_receipt(&mut tx, &proof, account, operation_id, at)
            .await?
            .ok_or(TaskFailure::NotFound)?;
        if receipt.expired {
            return Err(TaskFailure::Gone("idempotency_expired"));
        }
        let mut document = json!({
            "operation_id": operation_id,
            "operation_type": OperationKind::CreateWorkspace.as_str(),
            "status": if receipt.succeeded { "committed" } else { "rejected" },
            "created_at": ts(receipt.completed_at),
        });
        if let Some((id, revision)) = receipt.workspace {
            document["target"] =
                json!({ "kind": "workspace", "id": id, "revision": revision.to_string() });
        }
        if !receipt.succeeded
            && let Some(code) = receipt
                .body
                .as_ref()
                .and_then(|body| body.pointer("/error/code"))
        {
            document["outcome_code"] = code.clone();
        }
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json: document.to_string(),
            replay: false,
        })
    }

    async fn get_workspace(&self, workspace_id: [u8; 16]) -> Result<WorkspaceRow, IdentityError> {
        let row: Option<(String, i64, OffsetDateTime)> = sqlx::query_as(
            "SELECT name, revision, created_at FROM aw.workspaces
             WHERE workspace_id = $1 AND archived_at IS NULL",
        )
        .bind(uuid_of(workspace_id))
        .fetch_optional(&self.pool)
        .await
        .map_err(err_sql)?;
        let Some((name, revision, created_at)) = row else {
            return Err(IdentityError::NotFound);
        };
        Ok(WorkspaceRow {
            workspace_id,
            name,
            revision,
            role: "member",
            created_at: ts(created_at),
        })
    }

    async fn list_workspaces(&self, user_id: [u8; 16]) -> Result<Vec<WorkspaceRow>, IdentityError> {
        let rows: Vec<(Uuid, String, i64, String, OffsetDateTime)> = sqlx::query_as(
            "SELECT w.workspace_id, w.name, w.revision, m.role, w.created_at
             FROM aw.memberships m
             JOIN aw.workspaces w ON w.workspace_id = m.workspace_id
             WHERE m.user_id = $1 AND m.removed_at IS NULL AND w.archived_at IS NULL
             ORDER BY w.created_at, w.workspace_id",
        )
        .bind(uuid_of(user_id))
        .fetch_all(&self.pool)
        .await
        .map_err(err_sql)?;
        Ok(rows
            .into_iter()
            .map(|(id, name, revision, role, created)| WorkspaceRow {
                workspace_id: bytes(id),
                name,
                revision,
                role: match role.as_str() {
                    "owner" => "owner",
                    "admin" => "admin",
                    "viewer" => "viewer",
                    _ => "member",
                },
                created_at: ts(created),
            })
            .collect())
    }

    async fn patch_workspace(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        expected_revision: i64,
        name: String,
    ) -> Result<WorkspaceRow, IdentityError> {
        let name = workspace_name(&name)
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let (mut tx, _, _) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::WorkspaceManage,
        )
        .await?;
        let row: Option<(i64, OffsetDateTime)> = sqlx::query_as(
            "SELECT revision, created_at FROM aw.workspaces WHERE workspace_id = $1 FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((revision, created_at)) = row else {
            return Err(IdentityError::NotFound);
        };
        if revision != expected_revision {
            return Err(IdentityError::RevisionConflict);
        }
        sqlx::query(
            "UPDATE aw.workspaces SET name = $2, revision = revision + 1 WHERE workspace_id = $1",
        )
        .bind(uuid_of(workspace_id))
        .bind(&name)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(WorkspaceRow {
            workspace_id,
            name,
            revision: expected_revision + 1,
            role: "owner",
            created_at: ts(created_at),
        })
    }

    async fn list_members(&self, workspace_id: [u8; 16]) -> Result<Vec<MemberRow>, IdentityError> {
        let rows: Vec<(Uuid, String, String, i64, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT m.principal_id, u.display_name, m.role, m.revision, m.removed_at
             FROM aw.memberships m
             JOIN aw.human_users u ON u.user_id = m.user_id
             WHERE m.workspace_id = $1
             ORDER BY m.joined_at, m.principal_id",
        )
        .bind(uuid_of(workspace_id))
        .fetch_all(&self.pool)
        .await
        .map_err(err_sql)?;
        Ok(rows
            .into_iter()
            .map(|(id, display, role, revision, removed)| MemberRow {
                membership_id: bytes(id),
                principal_id: bytes(id),
                display_name: display,
                role,
                revision,
                status: if removed.is_some() {
                    "revoked"
                } else {
                    "active"
                },
            })
            .collect())
    }

    async fn revoke_member(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        membership_id: [u8; 16],
        expected_revision: i64,
    ) -> Result<MemberRow, IdentityError> {
        let (mut tx, _, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::MembersManage,
        )
        .await?;
        let row: Option<(Uuid, String, String, i64, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT m.principal_id, u.display_name, m.role, m.revision, m.removed_at
             FROM aw.memberships m
             JOIN aw.human_users u ON u.user_id = m.user_id
             WHERE m.workspace_id = $1 AND m.principal_id = $2
             FOR UPDATE OF m",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(membership_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((principal_id, display, role, revision, removed)) = row else {
            return Err(IdentityError::NotFound);
        };
        if removed.is_some() {
            return Err(IdentityError::Conflict);
        }
        if revision != expected_revision {
            return Err(IdentityError::RevisionConflict);
        }
        let owners: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.memberships m
             JOIN aw.principals p
               ON p.workspace_id = m.workspace_id AND p.principal_id = m.principal_id
             WHERE m.workspace_id = $1 AND m.role = 'owner'
               AND m.removed_at IS NULL AND p.disabled_at IS NULL",
        )
        .bind(uuid_of(workspace_id))
        .fetch_one(&mut *tx)
        .await
        .map_err(err_sql)?;
        if workspace::last_owner_protected(owners as u32, role == "owner", None) {
            return Err(IdentityError::LastOwner);
        }
        sqlx::query(
            "UPDATE aw.memberships SET removed_at = $3, revision = revision + 1
             WHERE workspace_id = $1 AND principal_id = $2",
        )
        .bind(uuid_of(workspace_id))
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "UPDATE aw.principals SET disabled_at = $3 WHERE workspace_id = $1 AND principal_id = $2",
        )
        .bind(uuid_of(workspace_id))
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        // Agents of the member, children included, hold no authority without their owner.
        sqlx::query(
            "UPDATE aw.api_tokens t SET revoked_at = $3
             FROM aw.principals p
             WHERE t.workspace_id = $1 AND t.revoked_at IS NULL
               AND p.workspace_id = t.workspace_id AND p.principal_id = t.principal_id
               AND (p.principal_id = $2 OR p.owner_principal_id = $2)",
        )
        .bind(uuid_of(workspace_id))
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(MemberRow {
            membership_id,
            principal_id: bytes(principal_id),
            display_name: display,
            role,
            revision: expected_revision + 1,
            status: "revoked",
        })
    }

    async fn create_invitation(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        email: String,
        role: String,
    ) -> Result<InvitationIssued, IdentityError> {
        let login = login_key(&email).map_err(|_| IdentityError::InvalidRequest)?;
        let invited = Role::parse(&role).ok_or(IdentityError::InvalidRequest)?;
        let secret = new_proof(CredentialKind::Invitation)?;
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::MembersManage,
        )
        .await?;
        // Accepting an invitation ends in a web session, so issuing one requires one.
        if access.class != ProofClass::WebSession
            || !access.role.is_some_and(|role| role.may_invite(invited))
        {
            return Err(IdentityError::PermissionDenied);
        }
        let invitation_id = new_id()?;
        let expires = at + INVITE_TTL;
        sqlx::query(
            "INSERT INTO aw.invitations (
                workspace_id, invitation_id, issued_by_principal_id, role, recipient_login_key,
                secret_hash, created_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(uuid_of(workspace_id))
        .bind(invitation_id)
        .bind(access.principal_id)
        .bind(&role)
        .bind(&login)
        .bind(secret.digest().as_storage_bytes().as_slice())
        .bind(at)
        .bind(expires)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(InvitationIssued {
            invitation_id: bytes(invitation_id),
            role,
            expires_at: ts(expires),
            invite_secret: secret.encode(),
        })
    }

    async fn list_invitations(
        &self,
        workspace_id: [u8; 16],
    ) -> Result<Vec<InvitationRow>, IdentityError> {
        type InvitationListRow = (
            Uuid,
            String,
            OffsetDateTime,
            Option<OffsetDateTime>,
            Option<OffsetDateTime>,
        );
        let rows: Vec<InvitationListRow> = sqlx::query_as(
            "SELECT invitation_id, role, expires_at, accepted_at, revoked_at
                 FROM aw.invitations WHERE workspace_id = $1 ORDER BY created_at",
        )
        .bind(uuid_of(workspace_id))
        .fetch_all(&self.pool)
        .await
        .map_err(err_sql)?;
        let at: OffsetDateTime = sqlx::query_scalar("SELECT pg_catalog.now()")
            .fetch_one(&self.pool)
            .await
            .map_err(err_sql)?;
        Ok(rows
            .into_iter()
            .map(|(id, role, expires, accepted, revoked)| InvitationRow {
                invitation_id: bytes(id),
                role,
                expires_at: ts(expires),
                status: if revoked.is_some() {
                    "revoked"
                } else if accepted.is_some() {
                    "accepted"
                } else if expires <= at {
                    "expired"
                } else {
                    "pending"
                },
            })
            .collect())
    }

    async fn revoke_invitation(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        invitation_id: [u8; 16],
    ) -> Result<InvitationRow, IdentityError> {
        let (mut tx, _, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::MembersManage,
        )
        .await?;
        let row: Option<(
            String,
            OffsetDateTime,
            Option<OffsetDateTime>,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "SELECT role, expires_at, accepted_at, revoked_at FROM aw.invitations
             WHERE workspace_id = $1 AND invitation_id = $2 FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(invitation_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((role, expires, accepted, revoked)) = row else {
            return Err(IdentityError::NotFound);
        };
        if accepted.is_some() || revoked.is_some() {
            return Err(IdentityError::Conflict);
        }
        sqlx::query(
            "UPDATE aw.invitations SET revoked_at = $3 WHERE workspace_id = $1 AND invitation_id = $2",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(invitation_id))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(InvitationRow {
            invitation_id,
            role,
            expires_at: ts(expires),
            status: "revoked",
        })
    }

    async fn create_group(&self, command: CreateGroup) -> Result<TaskOutcome, TaskFailure> {
        let name = group_name(&command.name).map_err(|_| TaskFailure::InvalidRequest)?;
        let members = member_set(command.member_principal_ids)?;
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::CreateGroup.as_str(),
            &json!({ "name": name, "member_principal_ids": members }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // `allows` judges an agent by its owner, but no agent manages members.
        if access.kind != PrincipalKind::Human || !access.allows(Action::MembersManage) {
            return Err(TaskFailure::PermissionDenied);
        }
        // The check above is all the authority a replay takes: its result names only the
        // members that the caller has just named again.
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        require_members(&mut tx, &access, workspace_id, &members, at).await?;
        let group_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.workspace_groups (workspace_id, group_id, name, revision)
             VALUES ($1, $2, $3, 1)",
        )
        .bind(workspace_id)
        .bind(group_id)
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        add_members(&mut tx, workspace_id, group_id, &members, at).await?;
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type)
             VALUES ($1, $2, 'group')",
        )
        .bind(workspace_id)
        .bind(group_id)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        // No message addresses a new group yet, so nobody's visible set changes and the
        // authorization epoch stays.
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateGroup,
                fingerprint: &digest,
                target_type: "group",
                target_id: group_id,
                project_id: None,
                status: 201,
                body: json!({
                    "group_id": group_id,
                    "name": name,
                    "revision": "1",
                    "member_principal_ids": members,
                }),
                succeeded: true,
                action: Action::MembersManage.scope(),
                version: 1,
                reason: None,
                event_type: Some("group.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn update_group(&self, command: UpdateGroup) -> Result<TaskOutcome, TaskFailure> {
        let name = command
            .name
            .as_deref()
            .map(group_name)
            .transpose()
            .map_err(|_| TaskFailure::InvalidRequest)?;
        let members = command.member_principal_ids.map(member_set).transpose()?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let group_id = uuid_of(command.group_id);
        // Null leaves the members alone, and an empty set removes them all.
        let digest = task::fingerprint(
            OperationKind::UpdateGroup.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "group_id": group_id,
                "member_principal_ids": members,
                "name": name,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if access.kind != PrincipalKind::Human || !access.allows(Action::MembersManage) {
            return Err(TaskFailure::PermissionDenied);
        }
        // As for a new group, the result names only the members that the caller named.
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let current =
            lock_group(&mut tx, workspace_id, group_id, command.expected_revision).await?;
        let name = name.unwrap_or(&current);
        let mut body = json!({ "group_id": group_id, "name": name });
        if let Some(members) = &members {
            let held: Vec<Uuid> = sqlx::query_scalar(
                "SELECT principal_id FROM aw.workspace_group_members
                 WHERE workspace_id = $1 AND group_id = $2",
            )
            .bind(workspace_id)
            .bind(group_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            // A member who no longer qualifies gains nothing by staying, since every read
            // checks the reader again. Refusing one would block edits to the others.
            let added: Vec<Uuid> = members
                .iter()
                .copied()
                .filter(|id| !held.contains(id))
                .collect();
            let removed: Vec<Uuid> = held
                .into_iter()
                .filter(|id| members.binary_search(id).is_err())
                .collect();
            require_members(&mut tx, &access, workspace_id, &added, at).await?;
            sqlx::query(
                "DELETE FROM aw.workspace_group_members
                 WHERE workspace_id = $1 AND group_id = $2 AND principal_id = ANY($3)",
            )
            .bind(workspace_id)
            .bind(group_id)
            .bind(&removed)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            add_members(&mut tx, workspace_id, group_id, &added, at).await?;
            // Leaving hides the messages sent to the group. Coming back shows them again.
            if !added.is_empty() || !removed.is_empty() {
                bump_authz(&mut tx, workspace_id)
                    .await
                    .map_err(|_| TaskFailure::Unavailable)?;
            }
            body["member_principal_ids"] = json!(members);
        }
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.workspace_groups SET name = $3, revision = revision + 1
             WHERE workspace_id = $1 AND group_id = $2 RETURNING revision",
        )
        .bind(workspace_id)
        .bind(group_id)
        .bind(name)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        body["revision"] = json!(revision.to_string());
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateGroup,
                fingerprint: &digest,
                target_type: "group",
                target_id: group_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: Action::MembersManage.scope(),
                version: revision,
                reason: None,
                event_type: Some("group.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn archive_group(&self, command: ArchiveGroup) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let group_id = uuid_of(command.group_id);
        let digest = task::fingerprint(
            OperationKind::ArchiveGroup.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "group_id": group_id,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if access.kind != PrincipalKind::Human || !access.allows(Action::MembersManage) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let name = lock_group(&mut tx, workspace_id, group_id, command.expected_revision).await?;
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.workspace_groups SET archived_at = $3, revision = revision + 1
             WHERE workspace_id = $1 AND group_id = $2 RETURNING revision",
        )
        .bind(workspace_id)
        .bind(group_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.workspace_objects SET archived_at = $3
             WHERE workspace_id = $1 AND object_id = $2 AND object_type = 'group'",
        )
        .bind(workspace_id)
        .bind(group_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        // The member rows stay as history. Every read skips an archived group.
        bump_authz(&mut tx, workspace_id)
            .await
            .map_err(|_| TaskFailure::Unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ArchiveGroup,
                fingerprint: &digest,
                target_type: "group",
                target_id: group_id,
                project_id: None,
                status: 200,
                body: json!({
                    "group_id": group_id,
                    "name": name,
                    "revision": revision.to_string(),
                    "archived_at": ts(at),
                }),
                succeeded: true,
                action: Action::MembersManage.scope(),
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: Some("group.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn create_service_principal(
        &self,
        command: CreateServicePrincipal,
    ) -> Result<TaskOutcome, TaskFailure> {
        let name = service_name(&command.name).map_err(|_| TaskFailure::InvalidRequest)?;
        validate_scopes(&command.scopes)?;
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::CreateServicePrincipal.as_str(),
            &json!({
                "name": name,
                "scopes": command.scopes,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if access.kind != PrincipalKind::Human
            || !access.allows(Action::CredentialsManage)
            || access.role != Some(Role::Owner)
        {
            return Err(TaskFailure::PermissionDenied);
        }
        let role = access.role.ok_or(TaskFailure::PermissionDenied)?;
        if !access::may_grant_service_scopes(role, &command.scopes) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let principal_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.principals (workspace_id, principal_id, kind, created_at)
             VALUES ($1, $2, 'service', $3)",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "INSERT INTO aw.service_principals (
                workspace_id, principal_id, name, permission_ceiling, revision, created_at
             ) VALUES ($1, $2, $3, $4, 1, $5)",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(name)
        .bind(sqlx::types::Json(scopes_json(&command.scopes)))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateServicePrincipal,
                fingerprint: &digest,
                target_type: "credential",
                target_id: principal_id,
                project_id: None,
                status: 201,
                body: json!({
                    "principal_id": principal_id,
                    "name": name,
                    "revision": "1",
                    "status": "active",
                    "authority": { "scopes": command.scopes },
                }),
                succeeded: true,
                action: Action::CredentialsManage.scope(),
                version: 1,
                reason: None,
                event_type: Some("credential.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn revoke_service_principal(
        &self,
        command: RevokeServicePrincipal,
    ) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let principal_id = uuid_of(command.principal_id);
        let digest = task::fingerprint(
            OperationKind::RevokeServicePrincipal.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "principal_id": principal_id,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if access.kind != PrincipalKind::Human
            || !access.allows(Action::CredentialsManage)
            || access.role != Some(Role::Owner)
        {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let row: Option<(
            String,
            sqlx::types::Json<Value>,
            i64,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "SELECT sp.name, sp.permission_ceiling, sp.revision, p.disabled_at
                 FROM aw.service_principals sp
                 JOIN aw.principals p
                   ON p.workspace_id = sp.workspace_id AND p.principal_id = sp.principal_id
                 WHERE sp.workspace_id = $1 AND sp.principal_id = $2 AND p.kind = 'service'
                 FOR UPDATE OF sp, p",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((name, ceiling, revision, disabled_at)) = row else {
            return Err(TaskFailure::NotFound);
        };
        if !action_list_only(&ceiling.0) {
            return Err(TaskFailure::Unavailable);
        }
        if revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if disabled_at.is_some() {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        sqlx::query(
            "UPDATE aw.principals SET disabled_at = $3
             WHERE workspace_id = $1 AND principal_id = $2 AND disabled_at IS NULL",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.service_principals SET revision = revision + 1
             WHERE workspace_id = $1 AND principal_id = $2 RETURNING revision",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.api_tokens SET revoked_at = GREATEST(created_at, $3)
             WHERE workspace_id = $1 AND principal_id = $2 AND revoked_at IS NULL",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.project_grants
             SET revoked_at = GREATEST(created_at, $3), revision = revision + 1
             WHERE workspace_id = $1 AND principal_id = $2 AND revoked_at IS NULL",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.subscriptions
             SET ended_at = GREATEST(created_at, $3), revision = revision + 1
             WHERE workspace_id = $1 AND subscriber_principal_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        bump_authz(&mut tx, workspace_id)
            .await
            .map_err(|_| TaskFailure::Unavailable)?;
        let scopes = read_scopes(ceiling.0);
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::RevokeServicePrincipal,
                fingerprint: &digest,
                target_type: "credential",
                target_id: principal_id,
                project_id: None,
                status: 200,
                body: json!({
                    "principal_id": principal_id,
                    "name": name,
                    "revision": next_revision.to_string(),
                    "status": "revoked",
                    "authority": { "scopes": scopes },
                }),
                succeeded: true,
                action: Action::CredentialsManage.scope(),
                version: next_revision,
                reason: Some(command.reason.as_str()),
                event_type: Some("credential.changed"),
                change: "invalidated",
            },
            at,
        )
        .await
    }

    async fn update_member(&self, command: UpdateMember) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let role = Role::parse(&command.role).ok_or(TaskFailure::InvalidRequest)?;
        if let Some(reason) = command.reason.as_deref() {
            checked_reason(reason)?;
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let membership_id = uuid_of(command.membership_id);
        let digest = task::fingerprint(
            OperationKind::UpdateMember.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "membership_id": membership_id,
                "reason": command.reason,
                "role": role.as_str(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // `allows` judges an agent by its owner, but no agent manages members.
        if access.kind != PrincipalKind::Human || !access.allows(Action::MembersManage) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let row: Option<(Uuid, String, String, i64, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT m.principal_id, u.display_name, m.role, m.revision, m.removed_at
             FROM aw.memberships m
             JOIN aw.human_users u ON u.user_id = m.user_id
             WHERE m.workspace_id = $1 AND m.principal_id = $2
             FOR UPDATE OF m",
        )
        .bind(workspace_id)
        .bind(membership_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((principal_id, display, current_role, revision, removed)) = row else {
            return Err(TaskFailure::NotFound);
        };
        if removed.is_some() {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        if revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let owners: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.memberships m
             JOIN aw.principals p
               ON p.workspace_id = m.workspace_id AND p.principal_id = m.principal_id
             WHERE m.workspace_id = $1 AND m.role = 'owner'
               AND m.removed_at IS NULL AND p.disabled_at IS NULL",
        )
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if workspace::last_owner_protected(owners as u32, current_role == "owner", Some(role)) {
            return Err(TaskFailure::Conflict(TaskConflict::LastOwner));
        }
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.memberships SET role = $3, revision = revision + 1
             WHERE workspace_id = $1 AND principal_id = $2
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(principal_id)
        .bind(role.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        bump_authz(&mut tx, workspace_id)
            .await
            .map_err(|_| TaskFailure::Unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateMember,
                fingerprint: &digest,
                target_type: "membership",
                target_id: principal_id,
                project_id: None,
                status: 200,
                body: json!({
                    "membership_id": principal_id,
                    "principal_id": principal_id,
                    "display_name": display,
                    "role": role.as_str(),
                    "revision": next_revision.to_string(),
                    "status": "active",
                }),
                succeeded: true,
                action: Action::MembersManage.scope(),
                version: next_revision,
                reason: command.reason.as_deref(),
                event_type: Some("membership.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn update_project(&self, command: UpdateProject) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.name.is_none()
            && command.description.is_none()
            && command.review_policy.is_none()
            && command.visibility.is_none()
            && command.allow_cross_project_dependencies.is_none()
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let name = command
            .name
            .as_deref()
            .map(|value| {
                workspace_name(value)
                    .map(str::to_owned)
                    .map_err(|_| TaskFailure::InvalidRequest)
            })
            .transpose()?;
        let description = command
            .description
            .as_deref()
            .map(checked_description)
            .transpose()?
            .map(str::to_owned);
        if let Some(policy) = &command.review_policy {
            checked_review_policy(policy)?;
        }
        let visibility = match command.visibility.as_deref() {
            None => None,
            Some("workspace" | "restricted") => command.visibility.clone(),
            Some(_) => return Err(TaskFailure::InvalidRequest),
        };
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let project_id = uuid_of(command.project_id);
        let digest = task::fingerprint(
            OperationKind::UpdateProject.as_str(),
            &json!({
                "allow_cross_project_dependencies": command.allow_cross_project_dependencies,
                "description": description,
                "expected_revision": command.expected_revision,
                "name": name,
                "project_id": project_id,
                "review_policy": command.review_policy.as_ref().map(|policy| {
                    let mut allowed_reviewer_kinds = policy.allowed_reviewer_kinds.clone();
                    allowed_reviewer_kinds.sort();
                    let mut required_check_ids = policy.required_check_ids.clone();
                    required_check_ids.sort();
                    json!({
                        "allowed_reviewer_kinds": allowed_reviewer_kinds,
                        "critical": policy.critical,
                        "require_review": policy.require_review,
                        "required_check_ids": required_check_ids,
                    })
                }),
                "visibility": visibility,
            }),
        )?;
        let (mut tx, access, at) =
            project_manage(&self.pool, &command.proof, workspace_id, project_id).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        type ProjectLock = (
            String,
            Option<String>,
            String,
            sqlx::types::Json<Value>,
            i64,
            OffsetDateTime,
        );
        let row: Option<ProjectLock> = sqlx::query_as(
            "SELECT name, description, visibility, policy, revision, created_at
             FROM aw.projects
             WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL
             FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((
            current_name,
            current_description,
            current_visibility,
            policy,
            revision,
            created_at,
        )) = row
        else {
            return Err(TaskFailure::NotFound);
        };
        if revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let next_name = name.unwrap_or(current_name);
        let next_description = description.or(current_description);
        let next_visibility = visibility.unwrap_or(current_visibility.clone());
        let mut next_policy = policy.0;
        {
            let object = next_policy
                .as_object_mut()
                .ok_or(TaskFailure::Unavailable)?;
            if let Some(review) = &command.review_policy {
                object.insert("require_review".into(), json!(review.require_review));
                object.insert("critical".into(), json!(review.critical));
                object.insert(
                    "allowed_reviewer_kinds".into(),
                    json!(review.allowed_reviewer_kinds),
                );
                object.insert(
                    "required_check_ids".into(),
                    json!(review.required_check_ids),
                );
            }
            if let Some(flag) = command.allow_cross_project_dependencies {
                object.insert("allow_cross_project_dependencies".into(), json!(flag));
            }
        }
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.projects
             SET name = $3, description = $4, visibility = $5, policy = $6, revision = revision + 1
             WHERE workspace_id = $1 AND project_id = $2
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(&next_name)
        .bind(&next_description)
        .bind(&next_visibility)
        .bind(sqlx::types::Json(next_policy.clone()))
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if next_visibility != current_visibility {
            bump_authz(&mut tx, workspace_id)
                .await
                .map_err(|_| TaskFailure::Unavailable)?;
        }
        let body = project_document(
            project_id,
            next_name,
            next_revision,
            created_at,
            next_visibility,
            &next_policy,
            next_description,
        )?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateProject,
                fingerprint: &digest,
                target_type: "project",
                target_id: project_id,
                project_id: Some(project_id),
                status: 200,
                body,
                succeeded: true,
                action: Action::ProjectsManage.scope(),
                version: next_revision,
                reason: None,
                event_type: Some("project.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn connect_repository(
        &self,
        command: ConnectRepository,
    ) -> Result<TaskOutcome, TaskFailure> {
        let name = workspace_name(&command.name)
            .map_err(|_| TaskFailure::InvalidRequest)?
            .to_owned();
        let remote_url = command
            .remote_url
            .as_deref()
            .map(checked_remote_url)
            .transpose()?
            .map(str::to_owned);
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let project_id = uuid_of(command.project_id);
        let digest = task::fingerprint(
            OperationKind::ConnectRepository.as_str(),
            &json!({
                "name": name,
                "project_id": project_id,
                "remote_url": remote_url,
            }),
        )?;
        let (mut tx, access, at) =
            project_manage(&self.pool, &command.proof, workspace_id, project_id).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let existing: Option<(Uuid, String, Option<OffsetDateTime>)> =
            if let Some(url) = &remote_url {
                sqlx::query_as(
                    "SELECT repository_id, name, archived_at FROM aw.repositories
                 WHERE workspace_id = $1 AND external_identity = $2
                 FOR UPDATE",
                )
                .bind(workspace_id)
                .bind(url)
                .fetch_optional(&mut *tx)
                .await
                .map_err(task::unavailable)?
            } else {
                None
            };
        let (repository_id, stored_name) =
            if let Some((repository_id, stored_name, archived_at)) = existing {
                if archived_at.is_some() {
                    return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
                }
                let linked_projects: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT project_id FROM aw.project_repositories
                     WHERE workspace_id = $1 AND repository_id = $2 AND archived_at IS NULL",
                )
                .bind(workspace_id)
                .bind(repository_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(task::unavailable)?;
                let mut can_see_existing = false;
                for linked_project_id in linked_projects {
                    if task::apply_gate(
                        task::gate_project(
                            &mut tx,
                            &access,
                            workspace_id,
                            linked_project_id,
                            Action::ProjectsRead,
                            at,
                        )
                        .await?,
                    )
                    .is_ok()
                    {
                        can_see_existing = true;
                        break;
                    }
                }
                if !can_see_existing {
                    return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
                }
                let link: Option<Option<OffsetDateTime>> = sqlx::query_scalar(
                    "SELECT archived_at FROM aw.project_repositories
                 WHERE workspace_id = $1 AND project_id = $2 AND repository_id = $3
                 FOR UPDATE",
                )
                .bind(workspace_id)
                .bind(project_id)
                .bind(repository_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(task::unavailable)?;
                if link.is_some() {
                    return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
                }
                (repository_id, stored_name)
            } else {
                let repository_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO aw.repositories (
                    workspace_id, repository_id, name, external_identity, revision
                 ) VALUES ($1, $2, $3, $4, 1)",
                )
                .bind(workspace_id)
                .bind(repository_id)
                .bind(&name)
                .bind(&remote_url)
                .execute(&mut *tx)
                .await
                .map_err(task::unavailable)?;
                sqlx::query(
                "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
                 VALUES ($1, $2, 'repository', $3)",
            )
            .bind(workspace_id)
            .bind(repository_id)
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
                (repository_id, name)
            };
        sqlx::query(
            "INSERT INTO aw.project_repositories (
                workspace_id, project_id, repository_id, revision
             ) VALUES ($1, $2, $3, 1)",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(repository_id)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ConnectRepository,
                fingerprint: &digest,
                target_type: "repository",
                target_id: repository_id,
                project_id: Some(project_id),
                status: 201,
                body: repository_document(
                    repository_id,
                    project_id,
                    stored_name,
                    1,
                    false,
                    remote_url,
                ),
                succeeded: true,
                action: Action::ProjectsManage.scope(),
                version: 1,
                reason: None,
                event_type: Some("repository.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn archive_repository(
        &self,
        command: ArchiveRepository,
    ) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let project_id = uuid_of(command.project_id);
        let repository_id = uuid_of(command.repository_id);
        let digest = task::fingerprint(
            OperationKind::ArchiveRepository.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "project_id": project_id,
                "reason": command.reason,
                "repository_id": repository_id,
            }),
        )?;
        let (mut tx, access, at) =
            project_manage(&self.pool, &command.proof, workspace_id, project_id).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let row: Option<(String, Option<String>, i64, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT r.name, r.external_identity, pr.revision, pr.archived_at
             FROM aw.project_repositories pr
             JOIN aw.repositories r USING (workspace_id, repository_id)
             WHERE pr.workspace_id = $1 AND pr.project_id = $2 AND pr.repository_id = $3
             FOR UPDATE OF pr, r",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(repository_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((name, remote_url, revision, archived_at)) = row else {
            return Err(TaskFailure::NotFound);
        };
        if revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if archived_at.is_some() {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.project_repositories
             SET archived_at = $4, revision = revision + 1
             WHERE workspace_id = $1 AND project_id = $2 AND repository_id = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(project_id)
        .bind(repository_id)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ArchiveRepository,
                fingerprint: &digest,
                target_type: "repository",
                target_id: repository_id,
                project_id: Some(project_id),
                status: 200,
                body: repository_document(
                    repository_id,
                    project_id,
                    name,
                    next_revision,
                    true,
                    remote_url,
                ),
                succeeded: true,
                action: Action::ProjectsManage.scope(),
                version: next_revision,
                reason: Some(command.reason.as_str()),
                event_type: Some("repository.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn issue_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        principal_id: [u8; 16],
        scopes: Vec<String>,
        expires_at: String,
        previous_token: Option<[u8; 16]>,
    ) -> Result<IssuedCredential, IdentityError> {
        let mut expires = parse_time(&expires_at)?;
        let secret = new_proof(CredentialKind::Bearer)?;
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::CredentialsManage,
        )
        .await?;
        if expires <= at || expires > at + TOKEN_MAX {
            return Err(IdentityError::InvalidRequest);
        }
        let target: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind, owner_principal_id FROM aw.principals
             WHERE workspace_id = $1 AND principal_id = $2 AND disabled_at IS NULL
             FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(principal_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((kind, owner)) = target else {
            return Err(IdentityError::NotFound);
        };
        if !may_issue_for(access.principal_id, uuid_of(principal_id), &kind, owner) {
            return Err(IdentityError::PermissionDenied);
        }
        if kind == "agent" {
            expires = within_lifetime(&mut tx, workspace_id, principal_id, expires).await?;
        }
        if let Some(previous) = previous_token {
            let revoked_rows = sqlx::query(
                "UPDATE aw.api_tokens SET revoked_at = $3
                 WHERE workspace_id = $1 AND api_token_id = $2 AND revoked_at IS NULL",
            )
            .bind(uuid_of(workspace_id))
            .bind(uuid_of(previous))
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(err_sql)?;
            if revoked_rows.rows_affected() != 1 {
                return Err(IdentityError::Conflict);
            }
        }
        let token_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.api_tokens (
                workspace_id, api_token_id, principal_id, issued_by_principal_id, previous_token_id,
                secret_hash, permission_ceiling, created_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(uuid_of(workspace_id))
        .bind(token_id)
        .bind(uuid_of(principal_id))
        .bind(access.principal_id)
        .bind(previous_token.map(uuid_of))
        .bind(secret.digest().as_storage_bytes().as_slice())
        .bind(sqlx::types::Json(scopes_json(&scopes)))
        .bind(at)
        .bind(expires)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(IssuedCredential {
            credential_id: bytes(token_id),
            principal_id,
            expires_at: ts(expires),
            scopes,
            token: secret.encode(),
        })
    }

    async fn revoke_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        credential_id: [u8; 16],
    ) -> Result<CredentialRow, IdentityError> {
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::CredentialsManage,
        )
        .await?;
        let row: Option<(
            Uuid,
            sqlx::types::Json<Value>,
            OffsetDateTime,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "SELECT principal_id, permission_ceiling, expires_at, revoked_at FROM aw.api_tokens
             WHERE workspace_id = $1 AND api_token_id = $2 FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(credential_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((principal_id, ceiling, expires, revoked)) = row else {
            return Err(IdentityError::NotFound);
        };
        // Checked before the already-revoked shortcut, which also discloses the row.
        // A disabled agent stays revocable by its owner.
        let permitted: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.principals
                WHERE workspace_id = $1 AND principal_id = $2
                  AND (principal_id = $3 OR (kind = 'agent' AND owner_principal_id = $3))
             ) OR EXISTS (
                SELECT 1 FROM aw.memberships
                WHERE workspace_id = $1 AND principal_id = $3
                  AND role = 'owner' AND removed_at IS NULL
             )",
        )
        .bind(uuid_of(workspace_id))
        .bind(principal_id)
        .bind(access.principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(err_sql)?;
        if !permitted {
            return Err(IdentityError::NotFound);
        }
        if revoked.is_none() {
            sqlx::query(
                "UPDATE aw.api_tokens SET revoked_at = $3
                 WHERE workspace_id = $1 AND api_token_id = $2 AND revoked_at IS NULL",
            )
            .bind(uuid_of(workspace_id))
            .bind(uuid_of(credential_id))
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(err_sql)?;
            bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        }
        tx.commit().await.map_err(err_sql)?;
        Ok(CredentialRow {
            credential_id,
            principal_id: bytes(principal_id),
            expires_at: ts(expires),
            scopes: read_scopes(ceiling.0),
            status: "revoked",
        })
    }

    async fn rotate_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        credential_id: [u8; 16],
    ) -> Result<IssuedCredential, IdentityError> {
        let secret = new_proof(CredentialKind::Bearer)?;
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::CredentialsManage,
        )
        .await?;
        let row: Option<(
            Uuid,
            sqlx::types::Json<Value>,
            OffsetDateTime,
            Option<OffsetDateTime>,
        )> = sqlx::query_as(
            "SELECT principal_id, permission_ceiling, expires_at, revoked_at FROM aw.api_tokens
             WHERE workspace_id = $1 AND api_token_id = $2 FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(credential_id))
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((principal_id, ceiling, expires, revoked)) = row else {
            return Err(IdentityError::NotFound);
        };
        let target: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind, owner_principal_id FROM aw.principals
             WHERE workspace_id = $1 AND principal_id = $2 AND disabled_at IS NULL
             FOR UPDATE",
        )
        .bind(uuid_of(workspace_id))
        .bind(principal_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(err_sql)?;
        let Some((kind, owner)) = target else {
            return Err(IdentityError::NotFound);
        };
        // Rotation returns a new secret, so it has no workspace-owner override.
        // A foreign credential reads as unknown.
        if !may_issue_for(access.principal_id, principal_id, &kind, owner) {
            return Err(IdentityError::NotFound);
        }
        if revoked.is_some() || expires <= at {
            return Err(IdentityError::Conflict);
        }
        if expires > at + TOKEN_MAX {
            return Err(IdentityError::InvalidRequest);
        }
        let expires = if kind == "agent" {
            within_lifetime(&mut tx, workspace_id, bytes(principal_id), expires).await?
        } else {
            expires
        };
        let revoked_rows = sqlx::query(
            "UPDATE aw.api_tokens SET revoked_at = $3
             WHERE workspace_id = $1 AND api_token_id = $2 AND revoked_at IS NULL",
        )
        .bind(uuid_of(workspace_id))
        .bind(uuid_of(credential_id))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        if revoked_rows.rows_affected() != 1 {
            return Err(IdentityError::Conflict);
        }
        let scopes = read_scopes(ceiling.0.clone());
        let token_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.api_tokens (
                workspace_id, api_token_id, principal_id, issued_by_principal_id, previous_token_id,
                secret_hash, permission_ceiling, created_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(uuid_of(workspace_id))
        .bind(token_id)
        .bind(principal_id)
        .bind(access.principal_id)
        .bind(uuid_of(credential_id))
        .bind(secret.digest().as_storage_bytes().as_slice())
        .bind(ceiling)
        .bind(at)
        .bind(expires)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(IssuedCredential {
            credential_id: bytes(token_id),
            principal_id: bytes(principal_id),
            expires_at: ts(expires),
            scopes,
            token: secret.encode(),
        })
    }

    async fn create_project(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        name: String,
        visibility: String,
        review_policy: String,
    ) -> Result<ProjectRow, IdentityError> {
        let name = workspace_name(&name)
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let visibility = if visibility == "workspace" {
            "workspace"
        } else {
            "restricted"
        };
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            Action::ProjectsManage,
        )
        .await?;
        let project_id = new_id()?;
        let policy: Value = serde_json::from_str(&review_policy).unwrap_or_else(|_| json!({}));
        sqlx::query(
            "INSERT INTO aw.projects (workspace_id, project_id, name, visibility, policy, revision, created_at)
             VALUES ($1, $2, $3, $4, $5, 1, $6)",
        )
        .bind(uuid_of(workspace_id))
        .bind(project_id)
        .bind(&name)
        .bind(visibility)
        .bind(sqlx::types::Json(policy.clone()))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
             VALUES ($1, $2, 'project', $2)",
        )
        .bind(uuid_of(workspace_id))
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "INSERT INTO aw.project_grants (
                workspace_id, grant_id, project_id, principal_id, granted_by_principal_id,
                permission_scope, revision, created_at
             ) VALUES ($1, $2, $3, $4, $4, $5, 1, $6)",
        )
        .bind(uuid_of(workspace_id))
        .bind(new_id()?)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(sqlx::types::Json(
            json!({"scopes": ["projects.read", "projects.manage"]}),
        ))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(ProjectRow {
            project_id: bytes(project_id),
            name,
            revision: 1,
            created_at: ts(at),
            visibility: visibility.to_owned(),
            review_policy: policy.to_string(),
        })
    }

    async fn grant_project(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        project_id: [u8; 16],
        principal_id: [u8; 16],
        scopes: Vec<String>,
    ) -> Result<GrantRow, IdentityError> {
        let (mut tx, at, authority) = grant_authority(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            uuid_of(project_id),
        )
        .await?;
        require_delegable(
            &mut tx,
            &authority,
            uuid_of(workspace_id),
            uuid_of(principal_id),
            &scopes,
        )
        .await?;
        let grant_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.project_grants (
                workspace_id, grant_id, project_id, principal_id, granted_by_principal_id,
                permission_scope, revision, created_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $8)",
        )
        .bind(uuid_of(workspace_id))
        .bind(grant_id)
        .bind(uuid_of(project_id))
        .bind(uuid_of(principal_id))
        .bind(authority.actor)
        .bind(sqlx::types::Json(scopes_json(&scopes)))
        .bind(at)
        .bind(authority.until)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        tx.commit().await.map_err(err_sql)?;
        Ok(GrantRow {
            grant_id: bytes(grant_id),
            project_id,
            principal_id,
            revision: 1,
            scopes,
            status: "active",
        })
    }

    async fn revoke_project_grant(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        project_id: [u8; 16],
        grant_id: [u8; 16],
        expected_revision: i64,
    ) -> Result<GrantRow, IdentityError> {
        let (mut tx, at, authority) = grant_authority(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            uuid_of(project_id),
        )
        .await?;
        let row: Option<(Uuid, i64, sqlx::types::Json<Value>, Option<OffsetDateTime>)> =
            sqlx::query_as(
                "SELECT principal_id, revision, permission_scope, revoked_at FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = $2 AND grant_id = $3 FOR UPDATE",
            )
            .bind(uuid_of(workspace_id))
            .bind(uuid_of(project_id))
            .bind(uuid_of(grant_id))
            .fetch_optional(&mut *tx)
            .await
            .map_err(err_sql)?;
        let Some((principal_id, revision, scope, revoked)) = row else {
            return Err(IdentityError::NotFound);
        };
        let scopes = read_scopes(scope.0);
        require_delegable(
            &mut tx,
            &authority,
            uuid_of(workspace_id),
            principal_id,
            &scopes,
        )
        .await?;
        if revision != expected_revision {
            return Err(IdentityError::RevisionConflict);
        }
        if revoked.is_none() {
            sqlx::query(
                "UPDATE aw.project_grants SET revoked_at = $4, revision = revision + 1
                 WHERE workspace_id = $1 AND grant_id = $2 AND project_id = $3",
            )
            .bind(uuid_of(workspace_id))
            .bind(uuid_of(grant_id))
            .bind(uuid_of(project_id))
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(err_sql)?;
            bump_authz(&mut tx, uuid_of(workspace_id)).await?;
        }
        tx.commit().await.map_err(err_sql)?;
        Ok(GrantRow {
            grant_id,
            project_id,
            principal_id: bytes(principal_id),
            revision: expected_revision + 1,
            scopes,
            status: "revoked",
        })
    }
}

impl RegistryStore for IdentityAdapter {
    async fn register_agent(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        display_name: String,
        parent_agent_id: Option<[u8; 16]>,
    ) -> Result<AgentRow, IdentityError> {
        let display = aw_domain::identity::display_name(&display_name)
            .map_err(|_| IdentityError::InvalidRequest)?
            .to_owned();
        let action = if parent_agent_id.is_some() {
            Action::AgentsSpawn
        } else {
            Action::AgentsRegister
        };
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Human,
            action,
        )
        .await?;
        // A parent of another member, or one that may no longer act, reads as unknown.
        let parent = match parent_agent_id {
            Some(parent) => Some(
                task::live_agent(&mut tx, uuid_of(workspace_id), uuid_of(parent))
                    .await
                    .map_err(err_sql)?
                    .filter(|parent| parent.owner == access.principal_id)
                    .ok_or(IdentityError::NotFound)?,
            ),
            None => None,
        };
        if let (Some(id), Some(parent)) = (parent_agent_id, &parent) {
            // No job moves an ended agent out of `active`, so its slot is freed here, by the
            // lifetime rule of `live_agent`: the earliest end from the agent up to the root.
            let (children, active, registered): (i64, i64, i64) = sqlx::query_as(
                "WITH RECURSIVE tree AS (
                    SELECT agent_id, parent_agent_id, lifecycle, lifetime_ends_at AS ends_at
                    FROM aw.agents WHERE workspace_id = $1 AND agent_id = $2
                    UNION ALL
                    SELECT a.agent_id, a.parent_agent_id, a.lifecycle,
                           LEAST(t.ends_at, a.lifetime_ends_at, a.created_at + $4 * interval '1 hour')
                    FROM aw.agents a JOIN tree t ON a.parent_agent_id = t.agent_id
                    WHERE a.workspace_id = $1
                 ), descendants AS (
                    SELECT t.parent_agent_id,
                           t.lifecycle = 'active' AND t.ends_at > clock_timestamp()
                               AND p.disabled_at IS NULL AS active
                    FROM tree t
                    JOIN aw.principals p ON p.workspace_id = $1 AND p.principal_id = t.agent_id
                    WHERE t.agent_id <> $2
                 )
                 SELECT count(*) FILTER (WHERE active AND parent_agent_id = $3),
                        count(*) FILTER (WHERE active), count(*)
                 FROM descendants",
            )
            .bind(uuid_of(workspace_id))
            .bind(parent.root)
            .bind(uuid_of(id))
            .bind(registry::CHILD_LIFETIME_HOURS)
            .fetch_one(&mut *tx)
            .await
            .map_err(err_sql)?;
            registry::check_child_slot(parent.depth, children, active, registered).map_err(
                |error| match error {
                    LineageError::Cycle => IdentityError::Conflict,
                    _ => IdentityError::InvalidRequest,
                },
            )?;
        }
        let lifetime = parent.map(|parent| {
            let day = at + Duration::hours(registry::CHILD_LIFETIME_HOURS);
            parent.until.map_or(day, |until| until.min(day))
        });
        let agent_id = new_id()?;
        sqlx::query(
            "INSERT INTO aw.principals (workspace_id, principal_id, kind, owner_principal_id, created_at)
             VALUES ($1, $2, 'agent', $3, $4)",
        )
        .bind(uuid_of(workspace_id))
        .bind(agent_id)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        sqlx::query(
            "INSERT INTO aw.agents (
                workspace_id, agent_id, parent_agent_id, display_name, lifecycle, revision, created_at,
                lifetime_ends_at
             ) VALUES ($1, $2, $3, $4, 'active', 1, $5, $6)",
        )
        .bind(uuid_of(workspace_id))
        .bind(agent_id)
        .bind(parent_agent_id.map(uuid_of))
        .bind(&display)
        .bind(at)
        .bind(lifetime)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(AgentRow {
            agent_id: bytes(agent_id),
            display_name: display,
            owner_id: bytes(access.principal_id),
            parent_agent_id,
            revision: 1,
            lifecycle: "active".into(),
            scopes: Vec::new(),
        })
    }

    async fn open_session(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        agent_id: [u8; 16],
        capabilities: String,
    ) -> Result<AgentSessionRow, IdentityError> {
        let (mut tx, access, at) = begin_as(
            &self.pool,
            &proof,
            uuid_of(workspace_id),
            PrincipalKind::Agent,
            Action::AgentsSession,
        )
        .await?;
        if access.principal_id != uuid_of(agent_id) {
            return Err(IdentityError::NotFound);
        }
        let session_id = new_id()?;
        let manifest: Value = serde_json::from_str(&capabilities).unwrap_or_else(|_| json!({}));
        sqlx::query(
            "INSERT INTO aw.agent_sessions (
                workspace_id, session_id, agent_id, api_token_id, integration_mode,
                capability_manifest, created_at, last_seen_at
             ) VALUES ($1, $2, $3, $4, 'direct', $5, $6, $6)",
        )
        .bind(uuid_of(workspace_id))
        .bind(session_id)
        .bind(uuid_of(agent_id))
        .bind(access.token_id)
        .bind(sqlx::types::Json(manifest))
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(err_sql)?;
        tx.commit().await.map_err(err_sql)?;
        Ok(AgentSessionRow {
            session_id: bytes(session_id),
            agent_id,
            last_seen_at: ts(at),
            ended_at: None,
        })
    }

    async fn heartbeat_session(
        &self,
        command: HeartbeatSession,
    ) -> Result<TaskOutcome, TaskFailure> {
        if !matches!(
            command.work_state.as_str(),
            "idle" | "working" | "blocked" | "waiting" | "reviewing" | "unknown"
        ) {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let agent_id = uuid_of(command.agent_id);
        let session_id = uuid_of(command.session_id);
        let digest = task::fingerprint(
            OperationKind::HeartbeatAgentSession.as_str(),
            &json!({
                "active_operation_ids": command.active_operation_ids,
                "active_task_ids": command.active_task_ids,
                "agent_id": agent_id,
                "session_id": session_id,
                "work_state": command.work_state,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        require_bound_agent(&access, agent_id)?;
        let session =
            load_bound_session(&mut tx, workspace_id, agent_id, session_id, access.token_id)
                .await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if session.ended_at.is_some() {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let seen_at: OffsetDateTime = sqlx::query_scalar(
            "UPDATE aw.agent_sessions
             SET last_seen_at = GREATEST(created_at, $4), reported_work_state = $5
             WHERE workspace_id = $1 AND agent_id = $2 AND session_id = $3 AND ended_at IS NULL
             RETURNING last_seen_at",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .bind(session_id)
        .bind(at)
        .bind(&command.work_state)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let body = session_document(
            session_id,
            agent_id,
            session.revision,
            "online",
            "active",
            Some(seen_at),
            None,
            None,
            uuid_of(command.incarnation),
        );
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::HeartbeatAgentSession,
                fingerprint: &digest,
                target_type: "session",
                target_id: session_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: Action::AgentsSession.scope(),
                version: session.revision,
                reason: None,
                event_type: Some("session.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn close_session(&self, command: CloseSession) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        checked_reason(&command.reason)?;
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let agent_id = uuid_of(command.agent_id);
        let session_id = uuid_of(command.session_id);
        let digest = task::fingerprint(
            OperationKind::CloseAgentSession.as_str(),
            &json!({
                "agent_id": agent_id,
                "expected_revision": command.expected_revision,
                "reason": command.reason,
                "session_id": session_id,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        require_bound_agent(&access, agent_id)?;
        let session =
            load_bound_session(&mut tx, workspace_id, agent_id, session_id, access.token_id)
                .await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if session.ended_at.is_some() {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        if session.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let (next_revision, ended_at): (i64, OffsetDateTime) = sqlx::query_as(
            "UPDATE aw.agent_sessions
             SET ended_at = GREATEST(created_at, $4), end_reason = $5,
                 capability_revision = capability_revision + 1
             WHERE workspace_id = $1 AND agent_id = $2 AND session_id = $3 AND ended_at IS NULL
             RETURNING capability_revision, ended_at",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .bind(session_id)
        .bind(at)
        .bind(&command.reason)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let body = session_document(
            session_id,
            agent_id,
            next_revision,
            "offline",
            "stopped",
            session.last_seen_at,
            Some(ended_at),
            Some(command.reason.as_str()),
            uuid_of(command.incarnation),
        );
        outbox::insert_receipt(
            &mut tx,
            Receipt {
                workspace_id,
                actor_id: access.principal_id,
                operation_id,
                kind: OperationKind::CloseAgentSession,
                fingerprint: &digest,
                target_type: "session",
                target_id: session_id,
                status: 200,
                body: &body,
                succeeded: true,
                at,
            },
        )
        .await
        .map_err(task::unavailable)?;
        task::recover_closed_session(
            &mut tx,
            workspace_id,
            session_id,
            at,
            access.principal_id,
            operation_id,
        )
        .await?;
        outbox::insert_audit(
            &mut tx,
            Audit {
                workspace_id,
                project_id: None,
                actor_id: access.principal_id,
                session_id: Some(session_id),
                operation_id: Some(operation_id),
                target_type: "session",
                target_id: session_id,
                target_version: next_revision,
                action: Action::AgentsSession.scope(),
                result: "succeeded",
                reason: Some(command.reason.as_str()),
                at,
                request_id: access.request_id,
            },
        )
        .await
        .map_err(task::unavailable)?;
        let facts = [Fact {
            event_type: "session.changed",
            aggregate_type: "session",
            aggregate_id: session_id,
            aggregate_version: next_revision,
            change: "updated",
        }];
        outbox::insert_facts(
            &mut tx,
            outbox::OutboxWrite {
                workspace_id,
                project_id: None,
                actor_id: access.principal_id,
                session_id: Some(session_id),
                operation_id,
                at,
                facts: &facts,
            },
        )
        .await
        .map_err(task::unavailable)?;
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn update_agent(&self, command: UpdateAgent) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.display_name.is_none()
            && command.scopes.is_none()
            && command.lifetime_expires_at.is_none()
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let display = match command.display_name.as_deref() {
            Some(value) => Some(
                display_name(value)
                    .map_err(|_| TaskFailure::InvalidRequest)?
                    .to_owned(),
            ),
            None => None,
        };
        if let Some(scopes) = command.scopes.as_deref() {
            validate_scopes(scopes)?;
        }
        let lifetime = match command.lifetime_expires_at.as_deref() {
            Some(value) => Some(
                OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                    .map_err(|_| TaskFailure::InvalidRequest)?,
            ),
            None => None,
        };
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let agent_id = uuid_of(command.agent_id);
        let normalized_lifetime = lifetime
            .map(|value| value.format(&time::format_description::well_known::Rfc3339))
            .transpose()
            .map_err(|_| TaskFailure::InvalidRequest)?;
        let digest = task::fingerprint(
            OperationKind::UpdateAgent.as_str(),
            &json!({
                "agent_id": agent_id,
                "display_name": display,
                "expected_revision": command.expected_revision,
                "lifetime_expires_at": normalized_lifetime,
                "scopes": command.scopes,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        require_human_agent_action(&access, Action::AgentsRegister)?;
        let agent =
            load_owned_agent(&mut tx, workspace_id, agent_id, access.principal_id, at).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if agent.disabled || agent.lifecycle != "active" {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        if agent.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if let Some(scopes) = command.scopes.as_deref() {
            narrow_ceiling(agent.ceiling.as_ref(), scopes)?;
        }
        let next_lifetime = match lifetime {
            Some(until) => Some(bound_lifetime(&mut tx, workspace_id, &agent, until, at).await?),
            None => agent.lifetime_ends_at,
        };
        if lifetime.is_some()
            && agent
                .lifetime_ends_at
                .is_some_and(|current| next_lifetime.is_some_and(|next| next > current))
        {
            return Err(TaskFailure::PermissionDenied);
        }
        let next_name = display.unwrap_or_else(|| agent.display_name.clone());
        let next_ceiling = command
            .scopes
            .as_ref()
            .map(|scopes| scopes_json(scopes))
            .or(agent.ceiling.clone());
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.agents
             SET display_name = $3, permission_ceiling = $4, lifetime_ends_at = $5,
                 revision = revision + 1
             WHERE workspace_id = $1 AND agent_id = $2
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .bind(&next_name)
        .bind(next_ceiling.as_ref().map(sqlx::types::Json))
        .bind(next_lifetime)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if command.scopes.is_some() || lifetime.is_some() {
            bump_authz(&mut tx, workspace_id)
                .await
                .map_err(|_| TaskFailure::Unavailable)?;
        }
        let body = project_agent(&mut tx, workspace_id, agent_id, at).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateAgent,
                fingerprint: &digest,
                target_type: "agent",
                target_id: agent_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: Action::AgentsRegister.scope(),
                version: next_revision,
                reason: None,
                event_type: Some("agent.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn deregister_agent(&self, command: DeregisterAgent) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        checked_reason(&command.reason)?;
        let workspace_id = uuid_of(command.workspace_id);
        let operation_id = uuid_of(command.operation_id);
        let agent_id = uuid_of(command.agent_id);
        let digest = task::fingerprint(
            OperationKind::DeregisterAgent.as_str(),
            &json!({
                "agent_id": agent_id,
                "expected_revision": command.expected_revision,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        require_human_agent_action(&access, Action::AgentsControl)?;
        let agent =
            load_owned_agent(&mut tx, workspace_id, agent_id, access.principal_id, at).await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if agent.disabled || agent.lifecycle != "active" {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        if agent.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let next_revision: i64 = sqlx::query_scalar(
            "UPDATE aw.agents SET lifecycle = 'stopped', revision = revision + 1
             WHERE workspace_id = $1 AND agent_id = $2 AND lifecycle = 'active'
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.principals SET disabled_at = $3
             WHERE workspace_id = $1 AND principal_id = $2 AND disabled_at IS NULL",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.agent_sessions
             SET ended_at = GREATEST(created_at, $3), end_reason = $4,
                 capability_revision = capability_revision + 1
             WHERE workspace_id = $1 AND agent_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .bind(at)
        .bind(&command.reason)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        bump_authz(&mut tx, workspace_id)
            .await
            .map_err(|_| TaskFailure::Unavailable)?;
        let mut body = json!({
            "agent_id": agent_id,
            "display_name": agent.display_name,
            "owner_id": agent.owner_id,
            "revision": next_revision.to_string(),
            "presence": "offline",
            "work_state": "unknown",
            "lifecycle": "stopped",
            "availability": "unknown",
            "authority": { "scopes": agent.ceiling.clone().map(read_scopes).unwrap_or_default() },
            "capabilities": [],
        });
        if let Some(parent_agent_id) = agent.parent_agent_id {
            body["parent_agent_id"] = json!(parent_agent_id);
        }
        if let Some(lifetime_ends_at) = agent.lifetime_ends_at {
            body["lifetime_expires_at"] = json!(ts(lifetime_ends_at));
        }
        outbox::insert_receipt(
            &mut tx,
            Receipt {
                workspace_id,
                actor_id: access.principal_id,
                operation_id,
                kind: OperationKind::DeregisterAgent,
                fingerprint: &digest,
                target_type: "agent",
                target_id: agent_id,
                status: 200,
                body: &body,
                succeeded: true,
                at,
            },
        )
        .await
        .map_err(task::unavailable)?;
        task::recover_agent_attempts(
            &mut tx,
            workspace_id,
            agent_id,
            at,
            access.principal_id,
            operation_id,
        )
        .await?;
        outbox::insert_audit(
            &mut tx,
            Audit {
                workspace_id,
                project_id: None,
                actor_id: access.principal_id,
                session_id: None,
                operation_id: Some(operation_id),
                target_type: "agent",
                target_id: agent_id,
                target_version: next_revision,
                action: Action::AgentsControl.scope(),
                result: "succeeded",
                reason: Some(command.reason.as_str()),
                at,
                request_id: access.request_id,
            },
        )
        .await
        .map_err(task::unavailable)?;
        let facts = [Fact {
            event_type: "agent.changed",
            aggregate_type: "agent",
            aggregate_id: agent_id,
            aggregate_version: next_revision,
            change: "updated",
        }];
        outbox::insert_facts(
            &mut tx,
            outbox::OutboxWrite {
                workspace_id,
                project_id: None,
                actor_id: access.principal_id,
                session_id: None,
                operation_id,
                at,
                facts: &facts,
            },
        )
        .await
        .map_err(task::unavailable)?;
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }
}

fn require_bound_agent(access: &task::Access, agent_id: Uuid) -> Result<(), TaskFailure> {
    if access.class != ProofClass::Bearer
        || access.kind != PrincipalKind::Agent
        || !access.allows(Action::AgentsSession)
    {
        return Err(TaskFailure::PermissionDenied);
    }
    if access.principal_id != agent_id {
        return Err(TaskFailure::NotFound);
    }
    Ok(())
}

fn require_human_agent_action(access: &task::Access, action: Action) -> Result<(), TaskFailure> {
    if access.kind != PrincipalKind::Human || !access.allows(action) {
        Err(TaskFailure::PermissionDenied)
    } else {
        Ok(())
    }
}

struct OwnedAgent {
    display_name: String,
    owner_id: Uuid,
    parent_agent_id: Option<Uuid>,
    revision: i64,
    lifecycle: String,
    lifetime_ends_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    ceiling: Option<Value>,
    disabled: bool,
}

type OwnedAgentRow = (
    String,
    Uuid,
    Option<Uuid>,
    i64,
    String,
    Option<OffsetDateTime>,
    OffsetDateTime,
    Option<Value>,
    Option<OffsetDateTime>,
);

async fn load_owned_agent(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    actor_id: Uuid,
    at: OffsetDateTime,
) -> Result<OwnedAgent, TaskFailure> {
    let row: Option<OwnedAgentRow> = sqlx::query_as(
        "SELECT a.display_name, p.owner_principal_id, a.parent_agent_id, a.revision, a.lifecycle,
                a.lifetime_ends_at, a.created_at, a.permission_ceiling, p.disabled_at
         FROM aw.agents a
         JOIN aw.principals p
           ON p.workspace_id = a.workspace_id AND p.principal_id = a.agent_id
         WHERE a.workspace_id = $1 AND a.agent_id = $2
         FOR UPDATE OF a, p",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((
        display_name,
        owner_id,
        parent_agent_id,
        revision,
        lifecycle,
        lifetime_ends_at,
        created_at,
        ceiling,
        disabled_at,
    )) = row
    else {
        return Err(TaskFailure::NotFound);
    };
    if owner_id != actor_id || lifetime_ends_at.is_some_and(|until| until <= at) {
        return Err(TaskFailure::NotFound);
    }
    Ok(OwnedAgent {
        display_name,
        owner_id,
        parent_agent_id,
        revision,
        lifecycle,
        lifetime_ends_at,
        created_at,
        ceiling,
        disabled: disabled_at.is_some(),
    })
}

fn narrow_ceiling(current: Option<&Value>, next: &[String]) -> Result<(), TaskFailure> {
    let Some(current) = current else {
        return Ok(());
    };
    let allowed = read_scopes(current.clone());
    if next
        .iter()
        .all(|scope| allowed.iter().any(|item| item == scope))
    {
        Ok(())
    } else {
        Err(TaskFailure::PermissionDenied)
    }
}

async fn bound_lifetime(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent: &OwnedAgent,
    until: OffsetDateTime,
    at: OffsetDateTime,
) -> Result<OffsetDateTime, TaskFailure> {
    if until <= at || until <= agent.created_at {
        return Err(TaskFailure::InvalidRequest);
    }
    if agent.parent_agent_id.is_none() {
        return Ok(until);
    }
    let parent = task::live_agent(
        tx,
        workspace_id,
        agent.parent_agent_id.ok_or(TaskFailure::NotFound)?,
    )
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    let child_cap = agent.created_at + Duration::hours(registry::CHILD_LIFETIME_HOURS);
    let bound = parent.until.map_or(child_cap, |end| end.min(child_cap));
    if until > bound {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(until)
    }
}

async fn project_agent(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    at: OffsetDateTime,
) -> Result<Value, TaskFailure> {
    let row: (
        String,
        Uuid,
        Option<Uuid>,
        i64,
        String,
        Option<OffsetDateTime>,
        Option<Value>,
    ) = sqlx::query_as(
        "SELECT a.display_name, p.owner_principal_id, a.parent_agent_id, a.revision, a.lifecycle,
                a.lifetime_ends_at, a.permission_ceiling
         FROM aw.agents a
         JOIN aw.principals p
           ON p.workspace_id = a.workspace_id AND p.principal_id = a.agent_id
         WHERE a.workspace_id = $1 AND a.agent_id = $2",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let observed: Option<(String,)> = sqlx::query_as(
        "SELECT s.reported_work_state
         FROM aw.agent_sessions s
         JOIN aw.api_tokens t
           ON (t.workspace_id, t.principal_id, t.api_token_id)
              = (s.workspace_id, s.agent_id, s.api_token_id)
         WHERE s.workspace_id = $1 AND s.agent_id = $2
           AND s.ended_at IS NULL AND t.revoked_at IS NULL AND t.expires_at > $3
           AND s.reported_work_state IS NOT NULL
         ORDER BY s.last_seen_at DESC NULLS LAST
         LIMIT 1",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let (presence, work_state) = match observed {
        Some((work_state,)) => ("online", work_state),
        None => ("unknown", "unknown".to_owned()),
    };
    let mut body = json!({
        "agent_id": agent_id,
        "display_name": row.0,
        "owner_id": row.1,
        "revision": row.3.to_string(),
        "presence": presence,
        "work_state": work_state,
        "lifecycle": row.4,
        "availability": "unknown",
        "authority": { "scopes": row.6.clone().map(read_scopes).unwrap_or_default() },
        "capabilities": [],
    });
    if let Some(parent) = row.2 {
        body["parent_agent_id"] = json!(parent);
    }
    if let Some(until) = row.5 {
        body["lifetime_expires_at"] = json!(ts(until));
    }
    Ok(body)
}

struct BoundSession {
    revision: i64,
    last_seen_at: Option<OffsetDateTime>,
    ended_at: Option<OffsetDateTime>,
}

async fn load_bound_session(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    session_id: Uuid,
    token_id: Option<Uuid>,
) -> Result<BoundSession, TaskFailure> {
    let Some(token_id) = token_id else {
        return Err(TaskFailure::PermissionDenied);
    };
    let row: Option<(i64, Option<OffsetDateTime>, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT capability_revision, last_seen_at, ended_at
         FROM aw.agent_sessions
         WHERE workspace_id = $1 AND agent_id = $2 AND session_id = $3 AND api_token_id = $4
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .bind(session_id)
    .bind(token_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((revision, last_seen_at, ended_at)) = row else {
        return Err(TaskFailure::NotFound);
    };
    Ok(BoundSession {
        revision,
        last_seen_at,
        ended_at,
    })
}

#[allow(clippy::too_many_arguments)]
fn session_document(
    session_id: Uuid,
    agent_id: Uuid,
    revision: i64,
    presence: &str,
    lifecycle: &str,
    last_seen_at: Option<OffsetDateTime>,
    ended_at: Option<OffsetDateTime>,
    cause: Option<&str>,
    incarnation: Uuid,
) -> Value {
    let mut body = json!({
        "session_id": session_id,
        "agent_id": agent_id,
        "revision": revision.to_string(),
        "presence": presence,
        "lifecycle": lifecycle,
        "capabilities": {
            "selected_version": aw_application::task::SESSION_VERSION,
            "capabilities": {},
            "deployment_incarnation": incarnation,
        },
    });
    if let Some(last_seen_at) = last_seen_at {
        body["last_seen_at"] = json!(ts(last_seen_at));
    }
    if let Some(ended_at) = ended_at {
        body["ended_at"] = json!(ts(ended_at));
    }
    if let Some(cause) = cause {
        body["cause"] = json!(cause);
    }
    body
}

/// Materialize only authorized projects and the public policy fields. The legacy
/// empty policy means the same defaults as task review; arbitrary policy JSON
/// must not become an extra disclosure channel.
pub(crate) async fn project_page_rows(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    projects: &[Uuid],
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<(Uuid, Value)>, aw_application::task::TaskFailure> {
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT project_id, name, revision, created_at, visibility, policy, description
        FROM aw.projects WHERE workspace_id=$1 AND project_id=ANY($2) AND archived_at IS NULL
          AND ($3::uuid IS NULL OR project_id>$3) ORDER BY project_id LIMIT $4",
    )
    .bind(workspace)
    .bind(projects)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(crate::task::unavailable)?;
    rows.into_iter()
        .map(|row| {
            let id: Uuid = row
                .try_get("project_id")
                .map_err(crate::task::unavailable)?;
            Ok((
                id,
                project_document(
                    id,
                    row.try_get("name").map_err(crate::task::unavailable)?,
                    row.try_get("revision").map_err(crate::task::unavailable)?,
                    row.try_get("created_at")
                        .map_err(crate::task::unavailable)?,
                    row.try_get("visibility")
                        .map_err(crate::task::unavailable)?,
                    &row.try_get::<Value, _>("policy")
                        .map_err(crate::task::unavailable)?,
                    row.try_get("description")
                        .map_err(crate::task::unavailable)?,
                )?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issuance_is_limited_to_self_or_owned_agent() {
        let member = Uuid::from_u128(1);
        let owner = Uuid::from_u128(2);
        let agent = Uuid::from_u128(3);
        assert!(may_issue_for(member, member, "human", None));
        assert!(!may_issue_for(member, owner, "human", None));
        assert!(may_issue_for(member, agent, "agent", Some(member)));
        assert!(!may_issue_for(member, agent, "agent", Some(owner)));
        assert!(!may_issue_for(owner, agent, "service", Some(owner)));
    }
}
