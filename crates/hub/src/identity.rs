use aw_application::{
    access::{self, Actor, Decision},
    identity::{
        AcceptInvite, Bootstrap, IdentityError, IdentityStore, Login, SessionOutcome, WorkspaceRow,
    },
    registry::{CloseSession, DeregisterAgent, HeartbeatSession, RegistryStore, UpdateAgent},
    task::{Proof, ReviewPolicy, TaskFailure},
    workspace::{
        ArchiveGroup, ArchiveRepository, ConnectRepository, CreateGroup, CreateServicePrincipal,
        CreateWorkspace, RevokeServicePrincipal, UpdateGroup, UpdateMember, UpdateProject,
        WorkspaceStore,
    },
};
use aw_domain::identity::{Action, CredentialClass, PrincipalKind};
use aw_domain::workspace::Role;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

use crate::{
    artifact::{ArchiveBody, canonical_id, object_body, present_name, revision},
    config::IdentitySettings,
    health::{self, REQUEST_ID_HEADER, VERSION, VERSION_HEADER, with_headers},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route("/v1/auth/bootstrap", post(bootstrap))
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/auth/session", get(session))
        .route("/v1/auth/session/refresh", post(refresh))
        .route("/v1/auth/invitations/accept", post(accept_invite))
        .route(
            "/v1/workspaces",
            get(list_workspaces).post(create_workspace),
        )
        .route(
            "/v1/workspace-creation-operations/{operation_id}",
            get(get_workspace_creation),
        )
        .route(
            "/v1/workspaces/{workspace_id}",
            get(get_workspace).patch(patch_workspace),
        )
        .route("/v1/workspaces/{workspace_id}/members", get(list_members))
        .route(
            "/v1/workspaces/{workspace_id}/members/{membership_id}",
            patch(update_member),
        )
        .route(
            "/v1/workspaces/{workspace_id}/members/{membership_id}/revoke",
            post(revoke_member),
        )
        .route(
            "/v1/workspaces/{workspace_id}/invitations",
            get(list_invitations).post(create_invitation),
        )
        .route(
            "/v1/workspaces/{workspace_id}/invitations/{invitation_id}/revoke",
            post(revoke_invitation),
        )
        .route(
            "/v1/workspaces/{workspace_id}/service-principals",
            post(create_service_principal),
        )
        .route(
            "/v1/workspaces/{workspace_id}/service-principals/{principal_id}/revoke",
            post(revoke_service_principal),
        )
        .route(
            "/v1/workspaces/{workspace_id}/credentials",
            get(crate::task::list_credentials).post(issue_credential),
        )
        .route(
            "/v1/workspaces/{workspace_id}/credentials/{credential_id}/rotate",
            post(rotate_credential),
        )
        .route(
            "/v1/workspaces/{workspace_id}/credentials/{credential_id}/revoke",
            post(revoke_credential),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects",
            get(crate::task::list_projects).post(create_project),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects/{project_id}",
            get(crate::task::get_project).patch(update_project),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects/{project_id}/repositories",
            get(crate::task::list_repositories).post(connect_repository),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects/{project_id}/repositories/{repository_id}/archive",
            post(archive_repository),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects/{project_id}/grants",
            get(crate::task::list_project_grants).post(grant_project),
        )
        .route(
            "/v1/workspaces/{workspace_id}/projects/{project_id}/grants/{project_grant_id}/revoke",
            post(revoke_grant),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents",
            get(crate::task::list_agents).post(register_agent),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}",
            get(crate::task::get_agent).patch(update_agent),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/deregister",
            post(deregister_agent),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/children",
            get(crate::task::list_child_agents).post(register_child),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions",
            get(crate::task::list_agent_sessions).post(open_session),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}",
            get(crate::task::get_agent_session),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}/heartbeat",
            post(heartbeat_session),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/sessions/{session_id}/close",
            post(close_session),
        )
}

pub(crate) struct Prepared {
    pub(crate) request_id: String,
}

#[allow(clippy::result_large_err)]
pub(crate) fn prepare(state: &health::HubState, headers: &HeaderMap) -> Result<Prepared, Response> {
    let request_id = health::request_id(state);
    if let Err(error) = health::negotiate(headers) {
        return Err(error.response(&request_id));
    }
    Ok(Prepared { request_id })
}

pub(crate) fn require_json(headers: &HeaderMap) -> Result<(), IdentityError> {
    let value = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .ok_or(IdentityError::MediaType)?;
    let media = value.split(';').next().unwrap_or(value).trim();
    if media.eq_ignore_ascii_case("application/json") {
        Ok(())
    } else {
        Err(IdentityError::MediaType)
    }
}

fn require_origin(headers: &HeaderMap, identity: &IdentitySettings) -> Result<(), IdentityError> {
    let trusted = identity
        .trusted_origin()
        .ok_or(IdentityError::Unavailable)?;
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .ok_or(IdentityError::OriginRejected)?;
    if origin == trusted {
        Ok(())
    } else {
        Err(IdentityError::OriginRejected)
    }
}

pub(crate) fn cookie_proof(headers: &HeaderMap) -> Option<String> {
    let header = headers.get(header::COOKIE)?.to_str().ok()?;
    header.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix("__Host-aw_session=").map(str::to_owned)
    })
}

pub(crate) fn bearer_proof(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .filter(|token| token.len() == 64)
        .map(str::to_owned)
}

fn csrf_header(headers: &HeaderMap) -> Option<&str> {
    headers.get("x-aw-csrf").and_then(|v| v.to_str().ok())
}

#[derive(Clone)]
pub(crate) enum Caller {
    Human {
        user_id: [u8; 16],
        session_id: Uuid,
        proof: String,
        display_name: String,
        idle_expires_at: String,
        principal_id: [u8; 16],
    },
    Bearer {
        workspace_id: [u8; 16],
        principal_id: [u8; 16],
        kind: PrincipalKind,
        user_id: Option<[u8; 16]>,
        scopes: Vec<String>,
    },
}

pub(crate) async fn authenticate(
    state: &health::HubState,
    headers: &HeaderMap,
    cookie_csrf: bool,
) -> Result<Caller, IdentityError> {
    if matches!(state.identity, IdentitySettings::Disabled) {
        return Err(IdentityError::Unavailable);
    }
    if let Some(token) = bearer_proof(headers) {
        let bearer = state.store.resolve_bearer(&token).await?;
        let kind = match bearer.kind.as_str() {
            "agent" => PrincipalKind::Agent,
            "service" => PrincipalKind::Service,
            _ => PrincipalKind::Human,
        };
        return Ok(Caller::Bearer {
            workspace_id: bearer.workspace_id,
            principal_id: bearer.principal_id,
            kind,
            user_id: bearer.user_id,
            scopes: bearer.scopes,
        });
    }
    let proof = cookie_proof(headers).ok_or(IdentityError::AuthenticationRequired)?;
    let session = state.store.session(&proof).await?;
    let session_id = Uuid::from_bytes(session.web_session_id);
    if cookie_csrf {
        let presented = csrf_header(headers).ok_or(IdentityError::CsrfFailed)?;
        if !state.identity.csrf_matches(&proof, session_id, presented) {
            return Err(IdentityError::CsrfFailed);
        }
        require_origin(headers, &state.identity)?;
    }
    Ok(Caller::Human {
        user_id: session.user_id,
        session_id,
        proof,
        display_name: session.display_name,
        idle_expires_at: session.idle_expires_at,
        principal_id: session.principal_id,
    })
}

async fn human_in_workspace(
    state: &health::HubState,
    caller: &Caller,
    workspace_id: Uuid,
    action: Action,
) -> Result<(), IdentityError> {
    match caller {
        Caller::Human { user_id, .. } => {
            let membership = state
                .store
                .membership(*user_id, *workspace_id.as_bytes())
                .await?;
            let role = Role::parse(&membership.role).ok_or(IdentityError::PermissionDenied)?;
            let actor = Actor {
                kind: PrincipalKind::Human,
                class: CredentialClass::WebSession,
                role: Some(role),
            };
            if access::authorize(actor, action) != Decision::Allow {
                return Err(IdentityError::PermissionDenied);
            }
            Ok(())
        }
        Caller::Bearer {
            workspace_id: bound,
            kind,
            user_id,
            scopes,
            ..
        } => {
            if *bound != *workspace_id.as_bytes() {
                return Err(IdentityError::NotFound);
            }
            let role = if let Some(user_id) = user_id {
                let membership = state.store.membership(*user_id, *bound).await?;
                Role::parse(&membership.role)
            } else {
                None
            };
            let actor = Actor {
                kind: *kind,
                class: CredentialClass::Bearer,
                role,
            };
            if access::authorize(actor, action) != Decision::Allow
                || !ceiling_permits(scopes, action)
            {
                return Err(IdentityError::PermissionDenied);
            }
            Ok(())
        }
    }
}

/// Refuse an unauthorized caller early and hand over the proof, which the store
/// checks again under its locks.
async fn management_proof(
    state: &health::HubState,
    headers: &HeaderMap,
    request_id: &str,
    caller: &Caller,
    workspace_id: Uuid,
    action: Action,
) -> Result<Proof, IdentityError> {
    human_in_workspace(state, caller, workspace_id, action).await?;
    crate::task::proof_of(caller, headers, request_id).map_err(|_| IdentityError::InvalidCredential)
}

fn action_scope(action: Action) -> &'static str {
    action.scope()
}

/// Token grant ∩ membership ACL. A scope absent from the ceiling cannot be used.
fn ceiling_permits(scopes: &[String], action: Action) -> bool {
    let required = action_scope(action);
    scopes.iter().any(|scope| scope == required)
}

pub(crate) fn fmt_id(bytes: [u8; 16]) -> String {
    Uuid::from_bytes(bytes).to_string()
}

fn identity_json(
    state: &health::HubState,
    outcome: &SessionOutcome,
    proof: &str,
) -> Result<Value, IdentityError> {
    let incarnation = state
        .identity
        .incarnation()
        .ok_or(IdentityError::Unavailable)?;
    let session_id = Uuid::from_bytes(outcome.session.web_session_id);
    let csrf = state
        .identity
        .csrf_proof(proof, session_id)
        .map_err(|_| IdentityError::Unavailable)?;
    Ok(json!({
        "principal_id": fmt_id(outcome.session.principal_id),
        "display_name": outcome.session.display_name,
        "csrf_token": csrf,
        "expires_at": outcome.session.idle_expires_at,
        "deployment_incarnation": incarnation.to_string(),
        "web_session_id": fmt_id(outcome.session.web_session_id),
    }))
}

fn workspace_json(row: &WorkspaceRow) -> Value {
    json!({
        "workspace_id": fmt_id(row.workspace_id),
        "name": row.name,
        "revision": row.revision.to_string(),
        "role": row.role,
        "created_at": row.created_at,
    })
}

fn set_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

pub(crate) fn ok_json(request_id: &str, status: StatusCode, body: Value) -> Response {
    let mut response = with_headers((status, Json(body)).into_response(), request_id);
    response
        .headers_mut()
        .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
    response
}

pub(crate) fn fail(request_id: &str, error: IdentityError) -> Response {
    let (status, code, message) = match error {
        IdentityError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            "Hub identity is unavailable.",
        ),
        IdentityError::InvalidRequest => (
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The request is malformed.",
        ),
        IdentityError::InvalidCredential => (
            StatusCode::UNAUTHORIZED,
            "invalid_credential",
            "The presented credential is invalid.",
        ),
        IdentityError::AuthenticationRequired => (
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "Authentication is required.",
        ),
        IdentityError::PermissionDenied => (
            StatusCode::FORBIDDEN,
            "permission_denied",
            "The caller is not authorized for this operation.",
        ),
        IdentityError::OriginRejected => (
            StatusCode::FORBIDDEN,
            "origin_rejected",
            "The request origin is not trusted.",
        ),
        IdentityError::CsrfFailed => (
            StatusCode::FORBIDDEN,
            "csrf_failed",
            "The CSRF proof is invalid.",
        ),
        IdentityError::NotFound => (
            StatusCode::NOT_FOUND,
            "not_found",
            "The requested resource was not found.",
        ),
        IdentityError::Conflict => (
            StatusCode::CONFLICT,
            "invalid_transition",
            "The operation conflicts with current identity state.",
        ),
        IdentityError::LastOwner => (
            StatusCode::CONFLICT,
            "last_owner",
            "The workspace must retain an active owner.",
        ),
        IdentityError::RevisionConflict => (
            StatusCode::CONFLICT,
            "revision_conflict",
            "The resource revision does not match.",
        ),
        IdentityError::MediaType => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type_unsupported",
            "The request media type is unsupported.",
        ),
    };
    let body = json!({
        "error": {
            "code": code,
            "message": message,
            "request_id": request_id,
        }
    });
    let mut response = with_headers((status, Json(body)).into_response(), request_id);
    if status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    let _ = REQUEST_ID_HEADER;
    response
}

#[derive(Deserialize)]
struct SetupBody {
    setup_secret: String,
    email: String,
    password: String,
    display_name: String,
    workspace_name: String,
}

#[derive(Deserialize)]
struct SignInBody {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct AcceptBody {
    invite_secret: String,
    display_name: Option<String>,
    password: Option<String>,
    email: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct WorkspaceEdit {
    expected_revision: String,
    name: String,
}

#[derive(Deserialize)]
struct RevisionReason {
    expected_revision: String,
    #[serde(default)]
    #[allow(dead_code)]
    reason: Option<String>,
    /// Refused by rotation, which keeps the old authority. Revocation grants none.
    #[serde(flatten)]
    unknown: Unknown,
}

/// Fields a body does not declare. Collected, not denied by serde, so the refusal
/// keeps the error contract and follows authentication.
type Unknown = serde_json::Map<String, Value>;

#[derive(Deserialize)]
struct InvitationCreate {
    email: String,
    role: String,
}

#[derive(Deserialize)]
struct CredentialCreate {
    principal_id: String,
    authority: AuthorityBody,
    expires_at: String,
    #[serde(flatten)]
    unknown: Unknown,
}

#[derive(Default, Deserialize)]
struct AuthorityBody {
    scopes: Vec<String>,
    /// Includes `project_ids`, `task_ids` and `resource_prefixes`: the Hub cannot
    /// enforce them, and dropping one would grant more than was asked for.
    #[serde(flatten)]
    unsupported: Unknown,
}

/// The scopes a body asks for, or a refusal when it also carries undeclared
/// fields, restrictions the Hub cannot enforce or scopes outside the contract.
/// The caller must store the scopes or refuse them, never drop them.
fn requested_scopes(
    authority: AuthorityBody,
    unknown: &Unknown,
) -> Result<Vec<String>, IdentityError> {
    let scopes = authority.scopes;
    // `scopes` items as constrained by the contract schema.
    let well_formed = |scope: &String| {
        scope.len() <= 100
            && scope.starts_with(|c: char| c.is_ascii_lowercase())
            && scope
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
    };
    let unique = scopes.iter().collect::<HashSet<_>>().len() == scopes.len();
    if unknown.is_empty()
        && authority.unsupported.is_empty()
        && scopes.len() <= 100
        && unique
        && scopes.iter().all(well_formed)
    {
        Ok(scopes)
    } else {
        Err(IdentityError::InvalidRequest)
    }
}

/// Agent registration stores no authority, so it refuses any requested scope
/// rather than reporting success without the bound.
fn refuse_agent_authority(body: &mut AgentRegister) -> Result<(), IdentityError> {
    let authority = body.authority.take().unwrap_or_default();
    if requested_scopes(authority, &body.unknown)?.is_empty() {
        Ok(())
    } else {
        Err(IdentityError::InvalidRequest)
    }
}

#[derive(Deserialize)]
struct ProjectCreate {
    name: String,
    review_policy: Value,
    #[serde(default)]
    visibility: Option<String>,
}

#[derive(Deserialize)]
struct ProjectAccessCreate {
    principal_id: String,
    authority: AuthorityBody,
    #[serde(default)]
    #[allow(dead_code)]
    reason: Option<String>,
    #[serde(flatten)]
    unknown: Unknown,
}

#[derive(Deserialize)]
struct AgentRegister {
    display_name: String,
    #[serde(default)]
    authority: Option<AuthorityBody>,
    // Declared by the contract and descriptive only; not recorded yet.
    // `lifetime_expires_at` is a restriction, so it is left to `unknown`.
    #[serde(default, rename = "harness")]
    _harness: Option<IgnoredAny>,
    #[serde(default, rename = "harness_version")]
    _harness_version: Option<IgnoredAny>,
    #[serde(default, rename = "provider")]
    _provider: Option<IgnoredAny>,
    #[serde(default, rename = "model")]
    _model: Option<IgnoredAny>,
    #[serde(flatten)]
    unknown: Unknown,
}

#[derive(Deserialize)]
struct SessionStart {
    negotiation: Value,
}

fn parse_revision(value: &str) -> Result<i64, IdentityError> {
    let parsed: i64 = value.parse().map_err(|_| IdentityError::InvalidRequest)?;
    if parsed < 1 {
        Err(IdentityError::InvalidRequest)
    } else {
        Ok(parsed)
    }
}

fn parse_uuid(value: &str) -> Result<Uuid, IdentityError> {
    Uuid::parse_str(value).map_err(|_| IdentityError::InvalidRequest)
}

async fn bootstrap(
    State(state): State<health::HubState>,
    headers: HeaderMap,
    Json(body): Json<SetupBody>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Err(error) =
        require_json(&headers).and_then(|_| require_origin(&headers, &state.identity))
    {
        return fail(&prepared.request_id, error);
    }
    if body.setup_secret.len() < 32 || body.setup_secret.len() > 512 {
        return fail(&prepared.request_id, IdentityError::InvalidRequest);
    }
    if !state.identity.bootstrap_matches(&body.setup_secret) {
        return fail(&prepared.request_id, IdentityError::InvalidCredential);
    }
    match state
        .store
        .bootstrap(Bootstrap {
            login_key: body.email,
            password: body.password,
            display_name: body.display_name,
            workspace_name: body.workspace_name,
        })
        .await
    {
        Ok(outcome) => match identity_json(&state, &outcome.session, &outcome.session.proof_hex) {
            Ok(identity) => {
                let body = json!({
                    "identity": identity,
                    "workspace": workspace_json(&outcome.workspace),
                });
                set_cookie(
                    ok_json(&prepared.request_id, StatusCode::CREATED, body),
                    &outcome.session.cookie,
                )
            }
            Err(error) => fail(&prepared.request_id, error),
        },
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn login(
    State(state): State<health::HubState>,
    headers: HeaderMap,
    Json(body): Json<SignInBody>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Err(error) =
        require_json(&headers).and_then(|_| require_origin(&headers, &state.identity))
    {
        return fail(&prepared.request_id, error);
    }
    match state
        .store
        .login(Login {
            login_key: body.email,
            password: body.password,
        })
        .await
    {
        Ok(outcome) => match identity_json(&state, &outcome, &outcome.proof_hex) {
            Ok(identity) => set_cookie(
                ok_json(&prepared.request_id, StatusCode::OK, identity),
                &outcome.cookie,
            ),
            Err(error) => fail(&prepared.request_id, error),
        },
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn session(State(state): State<health::HubState>, headers: HeaderMap) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match authenticate(&state, &headers, false).await {
        Ok(Caller::Human {
            display_name,
            idle_expires_at,
            principal_id,
            session_id,
            proof,
            ..
        }) => {
            let incarnation = match state.identity.incarnation() {
                Some(value) => value,
                None => return fail(&prepared.request_id, IdentityError::Unavailable),
            };
            let csrf = match state.identity.csrf_proof(&proof, session_id) {
                Ok(value) => value,
                Err(_) => return fail(&prepared.request_id, IdentityError::Unavailable),
            };
            ok_json(
                &prepared.request_id,
                StatusCode::OK,
                json!({
                    "principal_id": fmt_id(principal_id),
                    "display_name": display_name,
                    "csrf_token": csrf,
                    "expires_at": idle_expires_at,
                    "deployment_incarnation": incarnation.to_string(),
                    "web_session_id": session_id.to_string(),
                }),
            )
        }
        Ok(_) => fail(&prepared.request_id, IdentityError::PermissionDenied),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn refresh(State(state): State<health::HubState>, headers: HeaderMap) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match authenticate(&state, &headers, true).await {
        Ok(Caller::Human { proof, .. }) => match state.store.refresh(&proof).await {
            Ok(outcome) => match identity_json(&state, &outcome, &outcome.proof_hex) {
                Ok(identity) => set_cookie(
                    ok_json(&prepared.request_id, StatusCode::OK, identity),
                    &outcome.cookie,
                ),
                Err(error) => fail(&prepared.request_id, error),
            },
            Err(error) => fail(&prepared.request_id, error),
        },
        Ok(_) => fail(&prepared.request_id, IdentityError::PermissionDenied),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn logout(State(state): State<health::HubState>, headers: HeaderMap) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match authenticate(&state, &headers, true).await {
        Ok(Caller::Human { proof, .. }) => match state.store.logout(&proof).await {
            Ok(()) => {
                let mut response =
                    with_headers(StatusCode::NO_CONTENT.into_response(), &prepared.request_id);
                response
                    .headers_mut()
                    .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
                set_cookie(
                    response,
                    "__Host-aw_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
                )
            }
            Err(error) => fail(&prepared.request_id, error),
        },
        Ok(_) => fail(&prepared.request_id, IdentityError::PermissionDenied),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn accept_invite(
    State(state): State<health::HubState>,
    headers: HeaderMap,
    Json(body): Json<AcceptBody>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Err(error) =
        require_json(&headers).and_then(|_| require_origin(&headers, &state.identity))
    {
        return fail(&prepared.request_id, error);
    }
    match state
        .store
        .accept_invitation(AcceptInvite {
            invite_secret: body.invite_secret,
            login_key: body.email,
            password: body.password,
            display_name: body.display_name,
        })
        .await
    {
        Ok(outcome) => match identity_json(&state, &outcome.session, &outcome.session.proof_hex) {
            Ok(identity) => set_cookie(
                ok_json(
                    &prepared.request_id,
                    StatusCode::OK,
                    json!({
                        "identity": identity,
                        "workspace": workspace_json(&outcome.workspace),
                    }),
                ),
                &outcome.session.cookie,
            ),
            Err(error) => fail(&prepared.request_id, error),
        },
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn list_workspaces(State(state): State<health::HubState>, headers: HeaderMap) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match authenticate(&state, &headers, false).await {
        Ok(Caller::Human { user_id, .. }) => match state.store.list_workspaces(user_id).await {
            Ok(items) => ok_json(
                &prepared.request_id,
                StatusCode::OK,
                json!({
                    "items": items.iter().map(workspace_json).collect::<Vec<_>>(),
                    "next_cursor": Value::Null,
                }),
            ),
            Err(error) => fail(&prepared.request_id, error),
        },
        Ok(Caller::Bearer { workspace_id, .. }) => {
            match state.store.get_workspace(workspace_id).await {
                Ok(mut row) => {
                    row.role = "member";
                    ok_json(
                        &prepared.request_id,
                        StatusCode::OK,
                        json!({ "items": [workspace_json(&row)], "next_cursor": Value::Null }),
                    )
                }
                Err(error) => fail(&prepared.request_id, error),
            }
        }
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn create_workspace(
    State(state): State<health::HubState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: NameBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .create_workspace(CreateWorkspace {
                proof,
                operation_id,
                name: body.name,
            })
            .await,
    )
}

async fn get_workspace_creation(
    State(state): State<health::HubState>,
    Path(operation_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match crate::task::proof_of(&caller, &headers, &prepared.request_id) {
        Ok(proof) => proof,
        Err(error) => return crate::task::task_fail(&prepared.request_id, error),
    };
    let Some(operation_id) = Uuid::parse_str(&operation_id)
        .ok()
        .filter(|id| id.to_string() == operation_id)
    else {
        return fail(&prepared.request_id, IdentityError::InvalidRequest);
    };
    crate::task::into_response(
        &prepared.request_id,
        state
            .store
            .workspace_creation(proof, *operation_id.as_bytes())
            .await,
    )
}

async fn get_workspace(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) =
        human_in_workspace(&state, &caller, workspace_id, Action::WorkspaceRead).await
    {
        return fail(&prepared.request_id, error);
    }
    match state.store.get_workspace(*workspace_id.as_bytes()).await {
        Ok(mut row) => {
            if let Caller::Human { user_id, .. } = caller
                && let Ok(membership) = state
                    .store
                    .membership(user_id, *workspace_id.as_bytes())
                    .await
            {
                row.role = match membership.role.as_str() {
                    "owner" => "owner",
                    "admin" => "admin",
                    "viewer" => "viewer",
                    _ => "member",
                };
            }
            ok_json(&prepared.request_id, StatusCode::OK, workspace_json(&row))
        }
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn patch_workspace(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<WorkspaceEdit>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::WorkspaceManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .patch_workspace(proof, *workspace_id.as_bytes(), revision, body.name)
        .await
    {
        Ok(row) => ok_json(&prepared.request_id, StatusCode::OK, workspace_json(&row)),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn list_members(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) =
        human_in_workspace(&state, &caller, workspace_id, Action::WorkspaceRead).await
    {
        return fail(&prepared.request_id, error);
    }
    match state.store.list_members(*workspace_id.as_bytes()).await {
        Ok(items) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "items": items.iter().map(|row| json!({
                    "membership_id": fmt_id(row.membership_id),
                    "principal_id": fmt_id(row.principal_id),
                    "display_name": row.display_name,
                    "role": row.role,
                    "revision": row.revision.to_string(),
                    "status": row.status,
                })).collect::<Vec<_>>(),
                "next_cursor": Value::Null,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    role: String,
    #[serde(default, deserialize_with = "present_name")]
    reason: Option<String>,
}

async fn update_member(
    State(state): State<health::HubState>,
    Path((workspace_id, membership_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: MemberEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .update_member(UpdateMember {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                membership_id: *membership_id.as_bytes(),
                expected_revision: body.expected_revision,
                role: body.role,
                reason: body.reason,
            })
            .await,
    )
}

async fn revoke_member(
    State(state): State<health::HubState>,
    Path((workspace_id, membership_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<RevisionReason>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::MembersManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .revoke_member(
            proof,
            *workspace_id.as_bytes(),
            *membership_id.as_bytes(),
            revision,
        )
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "membership_id": fmt_id(row.membership_id),
                "principal_id": fmt_id(row.principal_id),
                "display_name": row.display_name,
                "role": row.role,
                "revision": row.revision.to_string(),
                "status": row.status,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn create_invitation(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<InvitationCreate>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::MembersManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    // `members.manage` lets a token list and revoke invitations. Issuing one could end
    // in a web session, so the contract requires a web session.
    if matches!(caller, Caller::Bearer { .. }) {
        return fail(&prepared.request_id, IdentityError::PermissionDenied);
    }
    match state
        .store
        .create_invitation(proof, *workspace_id.as_bytes(), body.email, body.role)
        .await
    {
        Ok(issued) => ok_json(
            &prepared.request_id,
            StatusCode::CREATED,
            json!({
                "invitation": {
                    "invitation_id": fmt_id(issued.invitation_id),
                    "role": issued.role,
                    "expires_at": issued.expires_at,
                    "status": "pending",
                    "revision": "1",
                },
                "invite_secret": issued.invite_secret,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn list_invitations(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) =
        human_in_workspace(&state, &caller, workspace_id, Action::MembersManage).await
    {
        return fail(&prepared.request_id, error);
    }
    match state.store.list_invitations(*workspace_id.as_bytes()).await {
        Ok(items) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "items": items.iter().map(|row| json!({
                    "invitation_id": fmt_id(row.invitation_id),
                    "role": row.role,
                    "expires_at": row.expires_at,
                    "status": row.status,
                    "revision": "1",
                })).collect::<Vec<_>>(),
                "next_cursor": Value::Null,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn revoke_invitation(
    State(state): State<health::HubState>,
    Path((workspace_id, invitation_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(_body): Json<RevisionReason>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::MembersManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .revoke_invitation(proof, *workspace_id.as_bytes(), *invitation_id.as_bytes())
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "invitation_id": fmt_id(row.invitation_id),
                "role": row.role,
                "expires_at": row.expires_at,
                "status": row.status,
                "revision": "1",
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupBody {
    name: String,
    #[serde(default, deserialize_with = "canonical_ids")]
    member_principal_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "present_name")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_ids")]
    member_principal_ids: Option<Vec<Uuid>>,
}

/// The set may be left out, but not sent as null.
fn present_ids<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<Uuid>>, D::Error> {
    canonical_ids(deserializer).map(Some)
}

fn canonical_ids<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Uuid>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|text| canonical_id(text))
        .collect()
}

pub(crate) async fn create_group(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: GroupBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .create_group(CreateGroup {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                name: body.name,
                member_principal_ids: body
                    .member_principal_ids
                    .iter()
                    .map(|id| *id.as_bytes())
                    .collect(),
            })
            .await,
    )
}

pub(crate) async fn update_group(
    State(state): State<health::HubState>,
    Path((workspace_id, group_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: GroupEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .update_group(UpdateGroup {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                group_id: *group_id.as_bytes(),
                expected_revision: body.expected_revision,
                name: body.name,
                member_principal_ids: body
                    .member_principal_ids
                    .map(|ids| ids.iter().map(|id| *id.as_bytes()).collect()),
            })
            .await,
    )
}

pub(crate) async fn archive_group(
    State(state): State<health::HubState>,
    Path((workspace_id, group_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: ArchiveBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .archive_group(ArchiveGroup {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                group_id: *group_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceCreateBody {
    name: String,
    authority: AuthorityBody,
}

async fn create_service_principal(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: ServiceCreateBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    let scopes = match requested_scopes(body.authority, &Unknown::new()) {
        Ok(scopes) => scopes,
        Err(_) => return crate::task::task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .create_service_principal(CreateServicePrincipal {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                name: body.name,
                scopes,
            })
            .await,
    )
}

async fn revoke_service_principal(
    State(state): State<health::HubState>,
    Path((workspace_id, principal_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: ArchiveBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .revoke_service_principal(RevokeServicePrincipal {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                principal_id: *principal_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn issue_credential(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<CredentialCreate>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::CredentialsManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let principal = match parse_uuid(&body.principal_id) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let scopes = match requested_scopes(body.authority, &body.unknown) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .issue_credential(
            proof,
            *workspace_id.as_bytes(),
            *principal.as_bytes(),
            scopes,
            body.expires_at,
            None,
        )
        .await
    {
        Ok(issued) => ok_json(
            &prepared.request_id,
            StatusCode::CREATED,
            json!({
                "credential": {
                    "credential_id": fmt_id(issued.credential_id),
                    "principal_id": fmt_id(issued.principal_id),
                    "revision": "1",
                    "expires_at": issued.expires_at,
                    "authority": { "scopes": issued.scopes },
                    "status": "active",
                },
                "token": issued.token,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn rotate_credential(
    State(state): State<health::HubState>,
    Path((workspace_id, credential_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<RevisionReason>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::CredentialsManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if !body.unknown.is_empty() {
        return fail(&prepared.request_id, IdentityError::InvalidRequest);
    }
    match state
        .store
        .rotate_credential(proof, *workspace_id.as_bytes(), *credential_id.as_bytes())
        .await
    {
        Ok(issued) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "credential": {
                    "credential_id": fmt_id(issued.credential_id),
                    "principal_id": fmt_id(issued.principal_id),
                    "revision": "1",
                    "expires_at": issued.expires_at,
                    "authority": { "scopes": issued.scopes },
                    "status": "active",
                },
                "token": issued.token,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn revoke_credential(
    State(state): State<health::HubState>,
    Path((workspace_id, credential_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(_body): Json<RevisionReason>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::CredentialsManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .revoke_credential(proof, *workspace_id.as_bytes(), *credential_id.as_bytes())
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "credential_id": fmt_id(row.credential_id),
                "principal_id": fmt_id(row.principal_id),
                // Revoking is the only change a credential row ever takes.
                "revision": "2",
                "expires_at": row.expires_at,
                "authority": { "scopes": row.scopes },
                "status": row.status,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn create_project(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<ProjectCreate>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::ProjectsManage,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .create_project(
            proof,
            *workspace_id.as_bytes(),
            body.name,
            body.visibility.unwrap_or_else(|| "restricted".into()),
            body.review_policy.to_string(),
        )
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::CREATED,
            json!({
                "project_id": fmt_id(row.project_id),
                "name": row.name,
                "revision": row.revision.to_string(),
                "created_at": row.created_at,
                "review_policy": serde_json::from_str::<Value>(&row.review_policy).unwrap_or(json!({})),
                "visibility": row.visibility,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectReviewPolicyBody {
    require_review: bool,
    allowed_reviewer_kinds: Vec<String>,
    required_check_ids: Vec<String>,
    critical: bool,
}

fn present_flag<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn present_policy<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ReviewPolicy>, D::Error> {
    let policy = ProjectReviewPolicyBody::deserialize(deserializer)?;
    Ok(Some(ReviewPolicy {
        require_review: policy.require_review,
        allowed_reviewer_kinds: policy.allowed_reviewer_kinds,
        required_check_ids: policy.required_check_ids,
        critical: policy.critical,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "present_name")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_name")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present_policy")]
    review_policy: Option<ReviewPolicy>,
    #[serde(default, deserialize_with = "present_name")]
    visibility: Option<String>,
    #[serde(default, deserialize_with = "present_flag")]
    allow_cross_project_dependencies: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryConnectBody {
    name: String,
    #[serde(default, deserialize_with = "present_name")]
    remote_url: Option<String>,
}

async fn update_project(
    State(state): State<health::HubState>,
    Path((workspace_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: ProjectEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .update_project(UpdateProject {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                project_id: *project_id.as_bytes(),
                expected_revision: body.expected_revision,
                name: body.name,
                description: body.description,
                review_policy: body.review_policy,
                visibility: body.visibility,
                allow_cross_project_dependencies: body.allow_cross_project_dependencies,
            })
            .await,
    )
}

async fn connect_repository(
    State(state): State<health::HubState>,
    Path((workspace_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: RepositoryConnectBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .connect_repository(ConnectRepository {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                project_id: *project_id.as_bytes(),
                name: body.name,
                remote_url: body.remote_url,
            })
            .await,
    )
}

async fn archive_repository(
    State(state): State<health::HubState>,
    Path((workspace_id, project_id, repository_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: ArchiveBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .archive_repository(ArchiveRepository {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                project_id: *project_id.as_bytes(),
                repository_id: *repository_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn grant_project(
    State(state): State<health::HubState>,
    Path((workspace_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ProjectAccessCreate>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) =
        human_in_workspace(&state, &caller, workspace_id, Action::ProjectsManage).await
    {
        return fail(&prepared.request_id, error);
    }
    let proof = match crate::task::proof_of(&caller, &headers, &prepared.request_id) {
        Ok(value) => value,
        Err(_) => return fail(&prepared.request_id, IdentityError::InvalidCredential),
    };
    let principal = match parse_uuid(&body.principal_id) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let scopes = match requested_scopes(body.authority, &body.unknown) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .grant_project(
            proof,
            *workspace_id.as_bytes(),
            *project_id.as_bytes(),
            *principal.as_bytes(),
            scopes,
        )
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::CREATED,
            json!({
                "project_grant_id": fmt_id(row.grant_id),
                "project_id": fmt_id(row.project_id),
                "principal_id": fmt_id(row.principal_id),
                "revision": row.revision.to_string(),
                "authority": { "scopes": row.scopes },
                "status": row.status,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn revoke_grant(
    State(state): State<health::HubState>,
    Path((workspace_id, project_id, grant_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<RevisionReason>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) =
        human_in_workspace(&state, &caller, workspace_id, Action::ProjectsManage).await
    {
        return fail(&prepared.request_id, error);
    }
    let proof = match crate::task::proof_of(&caller, &headers, &prepared.request_id) {
        Ok(value) => value,
        Err(_) => return fail(&prepared.request_id, IdentityError::InvalidCredential),
    };
    let revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    match state
        .store
        .revoke_project_grant(
            proof,
            *workspace_id.as_bytes(),
            *project_id.as_bytes(),
            *grant_id.as_bytes(),
            revision,
        )
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::OK,
            json!({
                "project_grant_id": fmt_id(row.grant_id),
                "project_id": fmt_id(row.project_id),
                "principal_id": fmt_id(row.principal_id),
                "revision": row.revision.to_string(),
                "authority": { "scopes": row.scopes },
                "status": row.status,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

fn agent_json(row: &aw_application::registry::AgentRow) -> Value {
    json!({
        "agent_id": fmt_id(row.agent_id),
        "display_name": row.display_name,
        "owner_id": fmt_id(row.owner_id),
        "revision": row.revision.to_string(),
        "presence": "offline",
        "work_state": "idle",
        "lifecycle": row.lifecycle,
        "availability": "unknown",
        "authority": { "scopes": row.scopes },
        "capabilities": [],
        "parent_agent_id": row.parent_agent_id.map(fmt_id),
    })
}

async fn register_agent(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(mut body): Json<AgentRegister>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::AgentsRegister,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) = refuse_agent_authority(&mut body) {
        return fail(&prepared.request_id, error);
    }
    match state
        .store
        .register_agent(proof, *workspace_id.as_bytes(), body.display_name, None)
        .await
    {
        Ok(row) => ok_json(&prepared.request_id, StatusCode::CREATED, agent_json(&row)),
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn register_child(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(mut body): Json<AgentRegister>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let proof = match management_proof(
        &state,
        &headers,
        &prepared.request_id,
        &caller,
        workspace_id,
        Action::AgentsSpawn,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return fail(&prepared.request_id, error),
    };
    if let Err(error) = refuse_agent_authority(&mut body) {
        return fail(&prepared.request_id, error);
    }
    match state
        .store
        .register_agent(
            proof,
            *workspace_id.as_bytes(),
            body.display_name,
            Some(*agent_id.as_bytes()),
        )
        .await
    {
        Ok(row) => {
            let mut body = agent_json(&row);
            if let Some(object) = body.as_object_mut() {
                object.remove("token");
            }
            ok_json(&prepared.request_id, StatusCode::CREATED, body)
        }
        Err(error) => fail(&prepared.request_id, error),
    }
}

async fn open_session(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<SessionStart>,
) -> Response {
    let prepared = match prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return fail(&prepared.request_id, error),
    };
    let Caller::Bearer {
        workspace_id: bound,
        principal_id,
        kind: PrincipalKind::Agent,
        ..
    } = &caller
    else {
        return fail(&prepared.request_id, IdentityError::PermissionDenied);
    };
    if bound != workspace_id.as_bytes() || principal_id != agent_id.as_bytes() {
        return fail(&prepared.request_id, IdentityError::NotFound);
    }
    // Undeclared or malformed versions read as an empty offer, which is refused.
    let versions: Vec<String> = body
        .negotiation
        .get("versions")
        .and_then(|versions| serde_json::from_value(versions.clone()).ok())
        .unwrap_or_default();
    if let Err(error) = aw_application::task::check_versions(&versions) {
        return crate::task::task_fail(&prepared.request_id, error);
    }
    let proof = match crate::task::proof_of(&caller, &headers, &prepared.request_id) {
        Ok(value) => value,
        Err(_) => return fail(&prepared.request_id, IdentityError::InvalidCredential),
    };
    match state
        .store
        .open_session(
            proof,
            *workspace_id.as_bytes(),
            *agent_id.as_bytes(),
            body.negotiation.to_string(),
        )
        .await
    {
        Ok(row) => ok_json(
            &prepared.request_id,
            StatusCode::CREATED,
            json!({
                "session_id": fmt_id(row.session_id),
                "agent_id": fmt_id(row.agent_id),
                "revision": "1",
                "presence": "online",
                "lifecycle": "active",
                "capabilities": {
                    "selected_version": aw_application::task::SESSION_VERSION,
                    "capabilities": {},
                    "deployment_incarnation": state.identity.incarnation().map(|id| id.to_string()),
                },
                "last_seen_at": row.last_seen_at,
            }),
        ),
        Err(error) => fail(&prepared.request_id, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionHeartbeatBody {
    work_state: String,
    #[serde(default)]
    active_task_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    active_operation_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionCloseBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    reason: String,
}

fn unique_ids(ids: &Option<Vec<Uuid>>) -> Result<(), TaskFailure> {
    let Some(ids) = ids else {
        return Ok(());
    };
    if ids.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut seen = HashSet::new();
    if ids.iter().any(|id| !seen.insert(*id)) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

async fn heartbeat_session(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id, session_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: SessionHeartbeatBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    if let Err(error) =
        unique_ids(&body.active_task_ids).and(unique_ids(&body.active_operation_ids))
    {
        return crate::task::task_fail(&request_id, error);
    }
    let Some(incarnation) = state.identity.incarnation() else {
        return crate::task::task_fail(&request_id, TaskFailure::Unavailable);
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .heartbeat_session(HeartbeatSession {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                agent_id: *agent_id.as_bytes(),
                session_id: *session_id.as_bytes(),
                work_state: body.work_state,
                active_task_ids: body
                    .active_task_ids
                    .unwrap_or_default()
                    .into_iter()
                    .map(|id| *id.as_bytes())
                    .collect(),
                active_operation_ids: body
                    .active_operation_ids
                    .unwrap_or_default()
                    .into_iter()
                    .map(|id| *id.as_bytes())
                    .collect(),
                incarnation: *incarnation.as_bytes(),
            })
            .await,
    )
}

fn present_authority<'de, D>(deserializer: D) -> Result<Option<AuthorityBody>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(AuthorityBody::deserialize(deserializer)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "present_name")]
    display_name: Option<String>,
    #[serde(default, deserialize_with = "present_authority")]
    authority: Option<AuthorityBody>,
    #[serde(default, deserialize_with = "present_name")]
    lifetime_expires_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentDeregisterBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    reason: String,
}

async fn update_agent(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: AgentEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    let scopes = match body.authority {
        Some(authority) => match requested_scopes(authority, &Unknown::new()) {
            Ok(scopes) => Some(scopes),
            Err(_) => return crate::task::task_fail(&request_id, TaskFailure::InvalidRequest),
        },
        None => None,
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .update_agent(UpdateAgent {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                agent_id: *agent_id.as_bytes(),
                expected_revision: body.expected_revision,
                display_name: body.display_name,
                scopes,
                lifetime_expires_at: body.lifetime_expires_at,
            })
            .await,
    )
}

async fn deregister_agent(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: AgentDeregisterBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .deregister_agent(DeregisterAgent {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                agent_id: *agent_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn close_session(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id, session_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) =
        match crate::task::mutation_preface(&state, &headers).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let body: SessionCloseBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return crate::task::task_fail(&request_id, error),
    };
    let Some(incarnation) = state.identity.incarnation() else {
        return crate::task::task_fail(&request_id, TaskFailure::Unavailable);
    };
    crate::task::into_response(
        &request_id,
        state
            .store
            .close_session(CloseSession {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                agent_id: *agent_id.as_bytes(),
                session_id: *session_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
                incarnation: *incarnation.as_bytes(),
            })
            .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_authority_accepts_the_contract_shape_only() {
        let authority = serde_json::from_value(json!({"scopes": ["tasks.read", "a_b-c.9"]}));
        let scopes = requested_scopes(authority.unwrap(), &Unknown::new());
        assert_eq!(scopes.unwrap(), ["tasks.read", "a_b-c.9"]);
        for scope in ["9a", ".a", "a b", "a:b", "é"] {
            let authority = AuthorityBody {
                scopes: vec![scope.to_owned()],
                ..AuthorityBody::default()
            };
            assert!(
                requested_scopes(authority, &Unknown::new()).is_err(),
                "{scope}"
            );
        }
    }

    #[test]
    fn agent_registration_accepts_no_scopes() {
        let register = |scopes: Value| {
            let mut body: AgentRegister = serde_json::from_value(json!({
                "display_name": "a", "harness": "h", "harness_version": "1",
                "provider": "p", "model": "m", "authority": { "scopes": scopes }
            }))
            .unwrap();
            refuse_agent_authority(&mut body)
        };
        assert!(register(json!([])).is_ok());
        assert!(register(json!(["tasks.read"])).is_err());
    }

    #[test]
    fn read_only_ceiling_rejects_writes() {
        let scopes = vec!["workspace.read".to_owned()];
        assert!(ceiling_permits(&scopes, Action::WorkspaceRead));
        assert!(!ceiling_permits(&scopes, Action::ProjectsManage));
        assert!(!ceiling_permits(&scopes, Action::WorkspaceManage));
        assert!(!ceiling_permits(&scopes, Action::CredentialsManage));
        assert!(!ceiling_permits(&scopes, Action::MembersManage));
    }
}
