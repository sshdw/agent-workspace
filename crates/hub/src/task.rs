//! REST task baseline. Authentication, CSRF and ceilings match the identity routes.

use aw_application::task::{
    CapabilityReport, ClaimTask, CreateTask, Negotiate, Proof, ProofClass, PublishResult,
    ReadLease, ReadOperation, ReadResult, ReadTask, ReviewPolicy, StartTask, TaskFailure,
    TaskOutcome, TaskStore,
};
use aw_domain::ownership::Ownership;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    health::{self, VERSION, VERSION_HEADER, with_headers},
    identity::{self, Caller},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route("/v1/workspaces/{workspace_id}/negotiate", post(negotiate))
        .route("/v1/workspaces/{workspace_id}/tasks", post(create_task))
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}",
            get(get_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/context",
            get(get_context),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/claim",
            post(claim_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/leases/{lease_id}",
            get(get_lease),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/start",
            post(start_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/results",
            post(publish_result),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/results/{result_id}",
            get(get_result),
        )
        .route(
            "/v1/workspaces/{workspace_id}/operations/{operation_id}",
            get(get_operation),
        )
}

fn task_fail(request_id: &str, error: TaskFailure) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = json!({
        "error": {
            "code": error.code(),
            "message": error.message(),
            "request_id": request_id,
        }
    });
    let mut response = with_headers((status, Json(body)).into_response(), request_id);
    response
        .headers_mut()
        .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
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
    response
}

fn outcome_response(request_id: &str, outcome: TaskOutcome) -> Response {
    let mut value: Value = serde_json::from_str(&outcome.body_json).unwrap_or_else(|_| {
        json!({
            "error": {
                "code": "service_unavailable",
                "message": "The task service is unavailable.",
            }
        })
    });
    if outcome.status >= 400
        && let Some(error) = value.get_mut("error").and_then(Value::as_object_mut)
    {
        error.insert("request_id".to_owned(), json!(request_id));
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = identity::ok_json(request_id, status, value);
    if outcome.replay {
        response
            .headers_mut()
            .insert("idempotent-replay", HeaderValue::from_static("true"));
    }
    if status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

fn proof_of(caller: &Caller, headers: &HeaderMap) -> Result<Proof, TaskFailure> {
    match caller {
        Caller::Bearer { .. } => {
            let hex = identity::bearer_proof(headers).ok_or(TaskFailure::InvalidCredential)?;
            Ok(Proof {
                class: ProofClass::Bearer,
                hex,
            })
        }
        Caller::Human { proof, .. } => Ok(Proof {
            class: ProofClass::WebSession,
            hex: proof.clone(),
        }),
    }
}

fn operation_key(headers: &HeaderMap) -> Result<[u8; 16], TaskFailure> {
    let raw = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .ok_or(TaskFailure::Precondition("precondition_required"))?;
    let id = Uuid::parse_str(raw).map_err(|_| TaskFailure::InvalidRequest)?;
    if raw != id.to_string() {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(*id.as_bytes())
}

fn parse_revision(value: &str) -> Result<i64, TaskFailure> {
    let parsed: i64 = value.parse().map_err(|_| TaskFailure::InvalidRequest)?;
    if parsed < 1 {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(parsed)
    }
}

fn into_response(request_id: &str, result: Result<TaskOutcome, TaskFailure>) -> Response {
    match result {
        Ok(outcome) => outcome_response(request_id, outcome),
        Err(error) => task_fail(request_id, error),
    }
}

#[derive(Deserialize)]
struct NegotiationBody {
    client_kind: String,
    client_version: String,
    versions: Vec<String>,
    capabilities: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    harness: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    adapter_id: Option<String>,
}

fn capability_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 100
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

async fn negotiate(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<NegotiationBody>,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if let Err(error) = identity::require_json(&headers) {
        return identity::fail(&prepared.request_id, error);
    }
    let caller = match identity::authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    if !matches!(
        body.client_kind.as_str(),
        "api" | "cli" | "mcp_stdio" | "mcp_http" | "runner" | "adapter"
    ) || body.client_version.is_empty()
        || body.client_version.len() > 200
        || body.capabilities.len() > 100
        || body.capabilities.iter().any(|item| !capability_name(item))
    {
        return task_fail(&prepared.request_id, TaskFailure::InvalidRequest);
    }
    let mut seen = body.capabilities.clone();
    seen.sort();
    seen.dedup();
    if seen.len() != body.capabilities.len() {
        return task_fail(&prepared.request_id, TaskFailure::InvalidRequest);
    }
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    let incarnation = state
        .identity
        .incarnation()
        .map(|id| id.to_string())
        .unwrap_or_default();
    if incarnation.is_empty() {
        return task_fail(&prepared.request_id, TaskFailure::Unavailable);
    }
    match state
        .tasks
        .negotiate(Negotiate {
            proof,
            workspace_id: *workspace_id.as_bytes(),
            versions: body.versions,
            capabilities: body.capabilities,
        })
        .await
    {
        Ok((reports, _)) => {
            let mut capabilities = serde_json::Map::new();
            for CapabilityReport {
                name,
                status,
                permitted,
                reason,
            } in reports
            {
                let mut entry = json!({ "status": status, "permitted": permitted });
                if let Some(reason) = reason {
                    entry["reason"] = json!(reason);
                }
                capabilities.insert(name, entry);
            }
            identity::ok_json(
                &prepared.request_id,
                StatusCode::OK,
                json!({
                    "selected_version": "1.0",
                    "capabilities": capabilities,
                    "deployment_incarnation": incarnation,
                }),
            )
        }
        Err(error) => task_fail(&prepared.request_id, error),
    }
}

#[derive(Deserialize)]
struct TaskCreateBody {
    project_id: Uuid,
    title: String,
    description: String,
    priority: i64,
    acceptance_criteria: Vec<String>,
    #[serde(default)]
    required_capabilities: Vec<String>,
    #[serde(default)]
    resource_requirements: Vec<Value>,
    #[serde(default)]
    input_artifacts: Vec<Value>,
    #[serde(default)]
    related: Vec<Value>,
    #[serde(default)]
    parent_task_id: Option<Uuid>,
    #[serde(default)]
    review_policy: Option<ReviewPolicyBody>,
}

#[derive(Deserialize)]
struct ReviewPolicyBody {
    require_review: bool,
    allowed_reviewer_kinds: Vec<String>,
    required_check_ids: Vec<String>,
    critical: bool,
}

async fn create_task(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<TaskCreateBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let priority = match aw_domain::task::priority(body.priority) {
        Ok(value) => value,
        Err(_) => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    let unsupported = body.parent_task_id.is_some()
        || !body.resource_requirements.is_empty()
        || !body.input_artifacts.is_empty()
        || !body.related.is_empty();
    into_response(
        &request_id,
        state
            .tasks
            .create_task(CreateTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                project_id: *body.project_id.as_bytes(),
                title: body.title,
                description: body.description,
                priority,
                acceptance_criteria: body.acceptance_criteria,
                required_capabilities: body.required_capabilities,
                review_policy: body.review_policy.map(|policy| ReviewPolicy {
                    require_review: policy.require_review,
                    allowed_reviewer_kinds: policy.allowed_reviewer_kinds,
                    required_check_ids: policy.required_check_ids,
                    critical: policy.critical,
                }),
                unsupported,
            })
            .await,
    )
}

fn cursor_query(uri: &axum::http::Uri) -> Option<String> {
    uri.query().and_then(|query| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            if key == "cursor" && !value.is_empty() {
                Some(value.to_owned())
            } else {
                None
            }
        })
    })
}

async fn get_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    read_task(&state, workspace_id, task_id, headers, None, false).await
}

async fn get_context(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    read_task(
        &state,
        workspace_id,
        task_id,
        headers,
        cursor_query(&uri),
        true,
    )
    .await
}

async fn read_task(
    state: &health::HubState,
    workspace_id: Uuid,
    task_id: Uuid,
    headers: HeaderMap,
    cursor: Option<String>,
    context: bool,
) -> Response {
    let prepared = match identity::prepare(state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match identity::authenticate(state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    let command = ReadTask {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        task_id: *task_id.as_bytes(),
        cursor,
    };
    let result = if context {
        state.tasks.get_context(command).await
    } else {
        state.tasks.get_task(command).await
    };
    into_response(&prepared.request_id, result)
}

#[derive(Deserialize)]
struct ClaimBody {
    expected_revision: String,
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    resource_set: Vec<Value>,
    #[serde(default)]
    recovery_id: Option<Uuid>,
    #[serde(default)]
    override_id: Option<Uuid>,
}

async fn claim_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ClaimBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .claim_task(ClaimTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                session_id: body.session_id.map(|id| *id.as_bytes()),
                unsupported: !body.resource_set.is_empty()
                    || body.recovery_id.is_some()
                    || body.override_id.is_some(),
            })
            .await,
    )
}

async fn get_lease(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, lease_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match identity::authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    into_response(
        &prepared.request_id,
        state
            .tasks
            .get_lease(ReadLease {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                lease_id: *lease_id.as_bytes(),
            })
            .await,
    )
}

#[derive(Deserialize)]
struct OwnedBody {
    ownership: OwnershipBody,
    expected_revision: String,
    context_version: String,
    #[serde(default)]
    #[allow(dead_code)]
    reason: Option<String>,
}

#[derive(Deserialize)]
struct OwnershipBody {
    attempt_id: Uuid,
    lease_id: Uuid,
    generation: String,
}

fn ownership_of(body: &OwnershipBody) -> Result<Ownership, TaskFailure> {
    Ownership::new(
        *body.attempt_id.as_bytes(),
        *body.lease_id.as_bytes(),
        parse_revision(&body.generation)?,
    )
    .ok_or(TaskFailure::InvalidRequest)
}

async fn start_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<OwnedBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    let ownership = match ownership_of(&body.ownership) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .start_task(StartTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                ownership,
                context_version: body.context_version,
            })
            .await,
    )
}

#[derive(Deserialize)]
struct ResultBody {
    ownership: OwnershipBody,
    expected_revision: String,
    summary: String,
    context_version: String,
    #[serde(default)]
    artifacts: Vec<Value>,
    #[serde(default)]
    git: Option<Value>,
    #[serde(default)]
    evidence: Vec<Value>,
}

async fn publish_result(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ResultBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    let ownership = match ownership_of(&body.ownership) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .publish_result(PublishResult {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                ownership,
                summary: body.summary,
                context_version: body.context_version,
                unsupported: !body.artifacts.is_empty()
                    || body.git.is_some()
                    || !body.evidence.is_empty(),
            })
            .await,
    )
}

async fn get_result(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, result_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match identity::authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    into_response(
        &prepared.request_id,
        state
            .tasks
            .get_result(ReadResult {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                result_id: *result_id.as_bytes(),
            })
            .await,
    )
}

async fn get_operation(
    State(state): State<health::HubState>,
    Path((workspace_id, operation_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let caller = match identity::authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    into_response(
        &prepared.request_id,
        state
            .tasks
            .get_operation(ReadOperation {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id: *operation_id.as_bytes(),
            })
            .await,
    )
}

async fn mutation_preface(
    state: &health::HubState,
    headers: &HeaderMap,
) -> Result<(String, Proof, [u8; 16]), Response> {
    let prepared = identity::prepare(state, headers)?;
    if let Err(error) = identity::require_json(headers) {
        return Err(identity::fail(&prepared.request_id, error));
    }
    let caller = match identity::authenticate(state, headers, true).await {
        Ok(caller) => caller,
        Err(error) => return Err(identity::fail(&prepared.request_id, error)),
    };
    let proof = match proof_of(&caller, headers) {
        Ok(proof) => proof,
        Err(error) => return Err(task_fail(&prepared.request_id, error)),
    };
    let operation_id = match operation_key(headers) {
        Ok(id) => id,
        Err(error) => return Err(task_fail(&prepared.request_id, error)),
    };
    Ok((prepared.request_id, proof, operation_id))
}
