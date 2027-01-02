//! REST task baseline. Authentication, CSRF and ceilings match the identity routes.

mod lifecycle;
mod salvage;

use aw_application::{
    context::CheckContext,
    task::{
        AcquireTaskLocks, AssignTask, CapabilityReport, ClaimTask, CompleteTask, CreateTask,
        EventPoll, EventScope, EventSnapshot, HandoffTask, HoldTask, InboxMark, ListConflicts,
        ListReady, ListTaskLocks, ListTaskPage, MarkInbox, MessageReference, MessageScope,
        Negotiate, OverrideConflict, Proof, ProofClass, PublishResult, ReadLease, ReadOperation,
        ReadRecovery, ReadResult, ReadTask, ReleaseLease, ReleaseLock, RenewLease,
        ReplaceDependencies, ResourceDeclaration, ResumeTask, ReviewPolicy, SaveCheckpoint,
        SendMessage, StartTask, Subscribe, SubscriptionTarget, TaskCollection, TaskFailure,
        TaskOutcome, TaskStore, Unsubscribe,
    },
};
use aw_domain::ownership::Ownership;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    artifact,
    health::{self, VERSION, VERSION_HEADER, with_headers},
    identity::{self, Caller},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route("/v1/workspaces/{workspace_id}/negotiate", post(negotiate))
        .route("/v1/workspaces/{workspace_id}/inbox", get(list_inbox))
        .route(
            "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/delivered",
            post(mark_inbox_delivered),
        )
        .route(
            "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/read",
            post(mark_inbox_read),
        )
        .route(
            "/v1/workspaces/{workspace_id}/inbox/{inbox_item_id}/ack",
            post(ack_inbox_event),
        )
        .route(
            "/v1/workspaces/{workspace_id}/messages",
            get(list_messages).post(send_message),
        )
        .route(
            "/v1/workspaces/{workspace_id}/messages/{message_id}",
            get(get_message),
        )
        .route(
            "/v1/workspaces/{workspace_id}/groups",
            get(list_groups).post(identity::create_group),
        )
        .route(
            "/v1/workspaces/{workspace_id}/groups/{group_id}",
            patch(identity::update_group),
        )
        .route(
            "/v1/workspaces/{workspace_id}/groups/{group_id}/archive",
            post(identity::archive_group),
        )
        .route(
            "/v1/workspaces/{workspace_id}/integrations",
            get(list_integrations),
        )
        .route(
            "/v1/workspaces/{workspace_id}/subscriptions",
            get(list_subscriptions).post(subscribe),
        )
        .route(
            "/v1/workspaces/{workspace_id}/subscriptions/{subscription_id}/revoke",
            post(unsubscribe),
        )
        .route("/v1/workspaces/{workspace_id}/tasks", get(list_tasks).post(create_task))
        .route(
            "/v1/workspaces/{workspace_id}/available-tasks",
            get(list_ready),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}",
            get(get_task).patch(lifecycle::update_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/dependencies",
            put(replace_dependencies),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/assignment",
            put(assign_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/context",
            get(get_context),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/context/check",
            post(check_context),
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
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/leases/{lease_id}/renew",
            post(renew_lease),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/leases/{lease_id}/release",
            post(release_lease),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/handoff",
            post(handoff_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/checkpoints",
            get(list_checkpoints).post(save_checkpoint),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/checkpoints/{checkpoint_id}",
            get(get_checkpoint),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery",
            get(list_recoveries),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}",
            get(get_recovery),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/reconcile",
            post(salvage::reconcile_task_recovery),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/salvage",
            post(salvage::propose_salvage),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery/{recovery_id}/salvage/{salvage_id}/decide",
            post(salvage::decide_salvage),
        )
        .route(
            "/v1/workspaces/{workspace_id}/events/snapshot",
            get(event_snapshot),
        )
        .route("/v1/workspaces/{workspace_id}/events", get(poll_events))
        .route(
            "/v1/workspaces/{workspace_id}/events/dead-letters",
            get(list_dead_letters),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/start",
            post(start_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/block",
            post(lifecycle::block_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/unblock",
            post(lifecycle::unblock_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/fail",
            post(lifecycle::fail_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/cancel",
            post(lifecycle::cancel_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/retry",
            post(lifecycle::retry_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/reopen",
            post(lifecycle::reopen_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/archive",
            post(lifecycle::archive_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/hold",
            post(hold_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/resume",
            post(resume_task),
        )
        .route(
            "/v1/workspaces/{workspace_id}/conflicts",
            get(list_conflicts),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/resource-locks",
            get(list_task_locks).post(acquire_task_locks),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/resource-locks/{resource_lock_id}/release",
            post(release_lock),
        )
        .route(
            "/v1/workspaces/{workspace_id}/conflicts/{conflict_id}/override",
            post(override_conflict),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/results",
            get(list_results).post(publish_result),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/complete",
            post(complete_task),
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

pub(crate) fn task_fail(request_id: &str, error: TaskFailure) -> Response {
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
    let mut response = if status == StatusCode::NO_CONTENT {
        let mut response = with_headers(status.into_response(), request_id);
        response
            .headers_mut()
            .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
        response
    } else {
        identity::ok_json(request_id, status, value)
    };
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

pub(crate) fn proof_of(caller: &Caller, headers: &HeaderMap) -> Result<Proof, TaskFailure> {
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

pub(crate) fn operation_key(headers: &HeaderMap) -> Result<[u8; 16], TaskFailure> {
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

pub(crate) fn parse_revision(value: &str) -> Result<i64, TaskFailure> {
    let parsed: i64 = value.parse().map_err(|_| TaskFailure::InvalidRequest)?;
    if parsed < 1 {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(parsed)
    }
}

pub(crate) fn into_response(
    request_id: &str,
    result: Result<TaskOutcome, TaskFailure>,
) -> Response {
    match result {
        Ok(outcome) => outcome_response(request_id, outcome),
        Err(error) => task_fail(request_id, error),
    }
}

#[derive(Deserialize)]
pub(super) struct NegotiationBody {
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

pub(super) async fn negotiate(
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

pub(super) async fn get_task(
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

#[derive(Deserialize)]
struct ContextCheckBody {
    context_version: String,
    task_revision: String,
}

async fn check_context(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ContextCheckBody>,
) -> Response {
    let (request_id, proof) = match csrf_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let task_revision = match parse_revision(&body.task_revision) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .check_context(CheckContext {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                task_revision,
                context_version: body.context_version,
            })
            .await,
    )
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
#[serde(deny_unknown_fields)]
struct ResourceBody {
    repository_id: Uuid,
    kind: String,
    path: String,
    access: String,
    #[serde(default)]
    worktree_id: Option<Uuid>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    evidence_id: Option<Uuid>,
}

#[derive(Deserialize)]
pub(super) struct ClaimBody {
    expected_revision: String,
    #[serde(default)]
    session_id: Option<Uuid>,
    #[serde(default)]
    resource_set: Vec<ResourceBody>,
    #[serde(default)]
    recovery_id: Option<Uuid>,
    #[serde(default)]
    override_id: Option<Uuid>,
}

fn declarations(items: Vec<ResourceBody>) -> Vec<ResourceDeclaration> {
    items
        .into_iter()
        .map(|item| ResourceDeclaration {
            repository_id: *item.repository_id.as_bytes(),
            kind: item.kind,
            path: item.path,
            access: item.access,
            worktree_id: item.worktree_id.map(|id| *id.as_bytes()),
            branch: item.branch,
        })
        .collect()
}

pub(super) async fn claim_task(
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
                resources: declarations(body.resource_set),
                override_id: body.override_id.map(|id| *id.as_bytes()),
                recovery: body.recovery_id.is_some(),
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
pub(super) struct OwnedBody {
    ownership: OwnershipBody,
    expected_revision: String,
    context_version: String,
    #[serde(default)]
    #[allow(dead_code)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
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

pub(super) async fn start_task(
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
pub(super) struct ResultBody {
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

pub(super) async fn publish_result(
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

async fn complete_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_revision = match body
        .get("expected_revision")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)
        .and_then(parse_revision)
    {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    let result_id = match body
        .get("result_id")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
    {
        Some(value) => value,
        None => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    let context_version = match body.get("context_version").and_then(Value::as_str) {
        Some(value) => value.to_owned(),
        None => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    let ownership = match body.get("ownership") {
        None => None,
        Some(value) => {
            let parsed = OwnershipBody {
                attempt_id: match value
                    .get("attempt_id")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())
                {
                    Some(id) => id,
                    None => return task_fail(&request_id, TaskFailure::InvalidRequest),
                },
                lease_id: match value
                    .get("lease_id")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())
                {
                    Some(id) => id,
                    None => return task_fail(&request_id, TaskFailure::InvalidRequest),
                },
                generation: match value.get("generation").and_then(Value::as_str) {
                    Some(text) => text.to_owned(),
                    None => return task_fail(&request_id, TaskFailure::InvalidRequest),
                },
            };
            match ownership_of(&parsed) {
                Ok(value) => Some(value),
                Err(error) => return task_fail(&request_id, error),
            }
        }
    };
    let reason = match body.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        _ => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    into_response(
        &request_id,
        state
            .tasks
            .complete_task(CompleteTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                result_id: *result_id.as_bytes(),
                context_version,
                ownership,
                reason,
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

pub(super) async fn get_operation(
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

fn query_param(uri: &axum::http::Uri, key: &str) -> Option<String> {
    uri.query()?.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key && !value.is_empty()).then(|| value.to_owned())
    })
}

fn page_limit(limit: Option<i64>) -> Result<i64, TaskFailure> {
    match limit {
        None => Ok(50),
        Some(value) if (1..=200).contains(&value) => Ok(value),
        Some(_) => Err(TaskFailure::InvalidRequest),
    }
}

fn page_uuid(value: &str) -> Result<Uuid, TaskFailure> {
    let invalid = TaskFailure::InvalidRequest;
    let id = Uuid::parse_str(value).map_err(|_| invalid)?;
    if id.to_string() != value {
        return Err(invalid);
    }
    Ok(id)
}

#[derive(Clone, Copy)]
enum CollectionRoute {
    Inbox,
    DeadLetters,
    Projects,
    Project(Uuid),
    Repositories(Uuid),
    ProjectGrants(Uuid),
    ExternalOperations,
    Agents,
    Agent(Uuid),
    AgentChildren(Uuid),
    AgentSessions(Uuid),
    AgentSession(Uuid, Uuid),
    Tasks,
    Checkpoints(Uuid),
    Checkpoint(Uuid, Uuid),
    ArtifactUpload(Uuid),
    Folders,
    Groups,
    Integrations,
    Subscriptions,
    Messages,
    Message(Uuid),
    Credentials,
    Artifacts,
    Artifact(Uuid),
    ArtifactVersions(Uuid),
    Results(Uuid),
    Reviews(Uuid),
    Recoveries(Uuid),
    Knowledge,
    KnowledgeVersions(Uuid),
    Search,
}

fn percent_decode(value: &str) -> Result<String, TaskFailure> {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hi = hex_nibble(bytes[index + 1])?;
                let lo = hex_nibble(bytes[index + 2])?;
                out.push((hi << 4) | lo);
                index += 3;
            }
            b'%' => return Err(TaskFailure::InvalidRequest),
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte if byte.is_ascii_graphic() || byte == b' ' => {
                out.push(byte);
                index += 1;
            }
            _ => return Err(TaskFailure::InvalidRequest),
        }
    }
    String::from_utf8(out).map_err(|_| TaskFailure::InvalidRequest)
}

fn hex_nibble(byte: u8) -> Result<u8, TaskFailure> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxMarkBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxAckBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    event_id: String,
}

fn mark_body(bytes: &[u8], mark: InboxMark) -> Result<(i64, InboxMark), TaskFailure> {
    let body: InboxMarkBody = artifact::object_body(bytes)?;
    Ok((body.expected_revision, mark))
}

fn ack_body(bytes: &[u8]) -> Result<(i64, InboxMark), TaskFailure> {
    let body: InboxAckBody = artifact::object_body(bytes)?;
    let event_id = artifact::canonical_id::<serde_json::Error>(&body.event_id)
        .map_err(|_| TaskFailure::InvalidRequest)?;
    let mark = InboxMark::Acknowledged {
        event_id: *event_id.as_bytes(),
    };
    Ok((body.expected_revision, mark))
}

async fn mark_inbox_delivered(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = mark_body(&bytes, InboxMark::Delivered);
    mark_inbox(state, target, headers, body).await
}

async fn mark_inbox_read(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let body = mark_body(&bytes, InboxMark::Read);
    mark_inbox(state, target, headers, body).await
}

async fn ack_inbox_event(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    mark_inbox(state, target, headers, ack_body(&bytes)).await
}

async fn mark_inbox(
    state: health::HubState,
    (workspace_id, inbox_item_id): (Uuid, Uuid),
    headers: HeaderMap,
    body: Result<(i64, InboxMark), TaskFailure>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (expected_revision, mark) = match body {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .mark_inbox(MarkInbox {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                inbox_item_id: *inbox_item_id.as_bytes(),
                expected_revision,
                mark,
            })
            .await,
    )
}

async fn list_inbox(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Inbox)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_dead_letters(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::DeadLetters)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_projects(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Projects)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn get_project(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, project_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::Project(page_uuid(&project_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_external_operations(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::ExternalOperations)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_project_grants(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, project_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::ProjectGrants(page_uuid(&project_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_repositories(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, project_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::Repositories(page_uuid(&project_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_agents(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Agents)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn get_agent(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path((workspace, agent))| {
            Ok((
                page_uuid(&workspace)?,
                CollectionRoute::Agent(page_uuid(&agent)?),
            ))
        });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_child_agents(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path((workspace, agent))| {
            Ok((
                page_uuid(&workspace)?,
                CollectionRoute::AgentChildren(page_uuid(&agent)?),
            ))
        });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_agent_sessions(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path((workspace, agent))| {
            Ok((
                page_uuid(&workspace)?,
                CollectionRoute::AgentSessions(page_uuid(&agent)?),
            ))
        });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn get_agent_session(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace, agent, session))| {
            Ok((
                page_uuid(&workspace)?,
                CollectionRoute::AgentSession(page_uuid(&agent)?, page_uuid(&session)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

async fn list_groups(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Groups)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_integrations(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Integrations)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_subscriptions(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Subscriptions)));
    list_page(&state, &headers, &uri, ids).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionBody {
    // As objects, since Serde would also read the fields of a target from an array.
    targets: Vec<serde_json::Map<String, Value>>,
    event_types: Vec<String>,
    #[serde(default, deserialize_with = "artifact::present_name")]
    event_scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionTargetBody {
    kind: String,
    id: String,
    #[serde(default, deserialize_with = "artifact::present_id")]
    project_id: Option<Uuid>,
    #[serde(default, deserialize_with = "present_revision")]
    revision: Option<i64>,
}

fn present_revision<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i64>, D::Error> {
    artifact::revision(deserializer).map(Some)
}

fn subscription_target(
    fields: serde_json::Map<String, Value>,
) -> Result<SubscriptionTarget, serde_json::Error> {
    let body: SubscriptionTargetBody = serde_json::from_value(Value::Object(fields))?;
    Ok(SubscriptionTarget {
        id: *artifact::canonical_id::<serde_json::Error>(&body.id)?.as_bytes(),
        kind: body.kind,
        project_id: body.project_id.map(|id| *id.as_bytes()),
        revision: body.revision,
    })
}

type Selection = (Vec<SubscriptionTarget>, Vec<String>, EventScope);

fn selection(bytes: &[u8]) -> Result<Selection, TaskFailure> {
    let body: SubscriptionBody = artifact::object_body(bytes)?;
    // The contract names no default. Leaving the scope out never widens it.
    let scope = match body.event_scope.as_deref() {
        None | Some("selected") => EventScope::Selected,
        Some("all_authorized") => EventScope::AllAuthorized,
        Some(_) => return Err(TaskFailure::InvalidRequest),
    };
    let targets = body
        .targets
        .into_iter()
        .map(subscription_target)
        .collect::<Result<_, _>>()
        .map_err(|_| TaskFailure::InvalidRequest)?;
    Ok((targets, body.event_types, scope))
}

async fn subscribe(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (targets, event_types, event_scope) = match selection(&bytes) {
        Ok(selection) => selection,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .subscribe(Subscribe {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                targets,
                event_types,
                event_scope,
            })
            .await,
    )
}

async fn unsubscribe(
    State(state): State<health::HubState>,
    Path((workspace_id, subscription_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: artifact::ArchiveBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .unsubscribe(Unsubscribe {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                subscription_id: *subscription_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn list_messages(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Messages)));
    list_page(&state, &headers, &uri, ids).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageRefBody {
    kind: String,
    id: Uuid,
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageScopeBody {
    kind: String,
    #[serde(default)]
    project_id: Option<Uuid>,
    #[serde(default)]
    task_id: Option<Uuid>,
    #[serde(default)]
    recipient_ids: Vec<Uuid>,
    #[serde(default)]
    group_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageWriteBody {
    scope: MessageScopeBody,
    kind: String,
    body: String,
    #[serde(default)]
    reply_to_id: Option<Uuid>,
    #[serde(default)]
    mentions: Vec<MessageRefBody>,
    #[serde(default)]
    related: Vec<MessageRefBody>,
}

fn message_reference(body: MessageRefBody) -> Result<MessageReference, TaskFailure> {
    Ok(MessageReference {
        kind: body.kind,
        id: *body.id.as_bytes(),
        project_id: body.project_id.map(|id| *id.as_bytes()),
        revision: body.revision.as_deref().map(parse_revision).transpose()?,
    })
}

async fn send_message(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: MessageWriteBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    let mentions = match body
        .mentions
        .into_iter()
        .map(message_reference)
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    let related = match body
        .related
        .into_iter()
        .map(message_reference)
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .send_message(SendMessage {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                scope: MessageScope {
                    kind: body.scope.kind,
                    project_id: body.scope.project_id.map(|id| *id.as_bytes()),
                    task_id: body.scope.task_id.map(|id| *id.as_bytes()),
                    recipient_ids: body
                        .scope
                        .recipient_ids
                        .into_iter()
                        .map(|id| *id.as_bytes())
                        .collect(),
                    group_ids: body
                        .scope
                        .group_ids
                        .into_iter()
                        .map(|id| *id.as_bytes())
                        .collect(),
                },
                kind: body.kind,
                body: body.body,
                reply_to_id: body.reply_to_id.map(|id| *id.as_bytes()),
                mentions,
                related,
            })
            .await,
    )
}

async fn get_message(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace, message))| {
                Ok((
                    page_uuid(&workspace)?,
                    CollectionRoute::Message(page_uuid(&message)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_credentials(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Credentials)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_tasks(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(workspace_id)| Ok((page_uuid(&workspace_id)?, CollectionRoute::Tasks)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_checkpoints(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace_id, task_id))| {
                Ok((
                    page_uuid(&workspace_id)?,
                    CollectionRoute::Checkpoints(page_uuid(&task_id)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

async fn get_checkpoint(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace, task, checkpoint))| {
            Ok((
                page_uuid(&workspace)?,
                CollectionRoute::Checkpoint(page_uuid(&task)?, page_uuid(&checkpoint)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn get_artifact_upload(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace, upload))| {
                Ok((
                    page_uuid(&workspace)?,
                    CollectionRoute::ArtifactUpload(page_uuid(&upload)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_folders(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Folders)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_artifacts(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Artifacts)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn get_artifact(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, artifact_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::Artifact(page_uuid(&artifact_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_artifact_versions(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, artifact_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::ArtifactVersions(page_uuid(&artifact_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

async fn list_results(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace_id, task_id))| {
                Ok((
                    page_uuid(&workspace_id)?,
                    CollectionRoute::Results(page_uuid(&task_id)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_reviews(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace_id, task_id))| {
                Ok((
                    page_uuid(&workspace_id)?,
                    CollectionRoute::Reviews(page_uuid(&task_id)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

async fn list_recoveries(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids =
        path.map_err(|_| TaskFailure::InvalidRequest)
            .and_then(|Path((workspace_id, task_id))| {
                Ok((
                    page_uuid(&workspace_id)?,
                    CollectionRoute::Recoveries(page_uuid(&task_id)?),
                ))
            });
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_knowledge(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Knowledge)));
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_knowledge_versions(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String)>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path.map_err(|_| TaskFailure::InvalidRequest).and_then(
        |Path((workspace_id, knowledge_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                CollectionRoute::KnowledgeVersions(page_uuid(&knowledge_id)?),
            ))
        },
    );
    list_page(&state, &headers, &uri, ids).await
}

pub(super) async fn list_search(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let ids = path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| Ok((page_uuid(&id)?, CollectionRoute::Search)));
    list_page(&state, &headers, &uri, ids).await
}

async fn list_page(
    state: &health::HubState,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    ids: Result<(Uuid, CollectionRoute), TaskFailure>,
) -> Response {
    let (workspace_id, route) = match ids {
        Ok(ids) => ids,
        Err(error) => return task_fail(&health::request_id(state), error),
    };
    // Never let scheme selection silently override a session on these reads.
    if headers.contains_key(header::AUTHORIZATION)
        && headers.get_all(header::COOKIE).iter().any(|header| {
            header.to_str().map_or(true, |cookie| {
                cookie
                    .split(';')
                    .any(|part| part.trim().starts_with("__Host-aw_session="))
            })
        })
    {
        return task_fail(&health::request_id(state), TaskFailure::InvalidCredential);
    }
    let bound_workspace = matches!(
        route,
        CollectionRoute::Inbox
            | CollectionRoute::DeadLetters
            | CollectionRoute::Projects
            | CollectionRoute::Project(_)
            | CollectionRoute::Repositories(_)
            | CollectionRoute::ProjectGrants(_)
            | CollectionRoute::ExternalOperations
            | CollectionRoute::Checkpoints(_)
            | CollectionRoute::Checkpoint(..)
            | CollectionRoute::Agent(_)
            | CollectionRoute::AgentChildren(_)
            | CollectionRoute::AgentSessions(_)
            | CollectionRoute::AgentSession(..)
            | CollectionRoute::ArtifactUpload(_)
            | CollectionRoute::Folders
            | CollectionRoute::Groups
            | CollectionRoute::Integrations
            | CollectionRoute::Subscriptions
            | CollectionRoute::Messages
            | CollectionRoute::Message(_)
            | CollectionRoute::Credentials
            | CollectionRoute::Artifacts
            | CollectionRoute::Artifact(_)
            | CollectionRoute::ArtifactVersions(_)
            | CollectionRoute::Results(_)
            | CollectionRoute::Recoveries(_)
            | CollectionRoute::Knowledge
            | CollectionRoute::KnowledgeVersions(_)
    )
    .then_some(workspace_id);
    let (request_id, proof, caller) =
        match read_preface_for_workspace_with_caller(state, headers, bound_workspace).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let command = match page_command(state, proof, uri, workspace_id, route) {
        Ok(command) => command,
        Err(error) => return task_fail(&request_id, error),
    };
    if matches!(route, CollectionRoute::DeadLetters)
        && matches!(
            caller,
            Caller::Bearer {
                kind: aw_domain::identity::PrincipalKind::Agent
                    | aw_domain::identity::PrincipalKind::Service,
                ..
            }
        )
    {
        return task_fail(&request_id, TaskFailure::PermissionDenied);
    }
    let (body, disclosure) = match state.tasks.list_task_page(command).await {
        Ok(page) => page,
        Err(error) => return task_fail(&request_id, error),
    };
    let response = crate::disclosure::page_json(disclosure, body.into());
    let mut response = with_headers(response, &request_id);
    response
        .headers_mut()
        .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
    response
}

fn page_command(
    state: &health::HubState,
    proof: Proof,
    uri: &axum::http::Uri,
    workspace_id: Uuid,
    route: CollectionRoute,
) -> Result<ListTaskPage, TaskFailure> {
    let invalid = TaskFailure::InvalidRequest;
    let mut params = std::collections::BTreeMap::new();
    for pair in uri
        .query()
        .filter(|q| !q.is_empty())
        .into_iter()
        .flat_map(|q| q.split('&'))
    {
        let (name, value) = pair.split_once('=').ok_or(invalid)?;
        if value.is_empty() || params.insert(name, value).is_some() {
            return Err(invalid);
        }
    }
    let parse_id = |value: &str| page_uuid(value).map(|id| *id.as_bytes());
    let target = if matches!(route, CollectionRoute::Inbox) {
        TaskCollection::Inbox
    } else if matches!(route, CollectionRoute::DeadLetters) {
        TaskCollection::DeadLetters
    } else if matches!(route, CollectionRoute::Projects) {
        TaskCollection::Projects
    } else if matches!(route, CollectionRoute::Groups) {
        TaskCollection::Groups
    } else if matches!(route, CollectionRoute::Integrations) {
        TaskCollection::Integrations
    } else if matches!(route, CollectionRoute::Subscriptions) {
        TaskCollection::Subscriptions
    } else if matches!(route, CollectionRoute::Messages) {
        TaskCollection::Messages {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
            task_id: params.remove("task_id").map(parse_id).transpose()?,
            before: params.remove("before").map(percent_decode).transpose()?,
            after: params.remove("after").map(percent_decode).transpose()?,
            oldest: match params.remove("sort") {
                None | Some("default") => false,
                Some("oldest") => true,
                _ => return Err(invalid),
            },
        }
    } else if let CollectionRoute::Message(id) = route {
        TaskCollection::Message {
            message_id: *id.as_bytes(),
        }
    } else if matches!(route, CollectionRoute::Credentials) {
        TaskCollection::Credentials
    } else if let CollectionRoute::Project(project_id) = route {
        TaskCollection::Project {
            project_id: *project_id.as_bytes(),
        }
    } else if let CollectionRoute::Repositories(project_id) = route {
        TaskCollection::Repositories {
            project_id: *project_id.as_bytes(),
        }
    } else if let CollectionRoute::ProjectGrants(project_id) = route {
        TaskCollection::ProjectGrants {
            project_id: *project_id.as_bytes(),
        }
    } else if matches!(route, CollectionRoute::ExternalOperations) {
        TaskCollection::ExternalOperations {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
            task_id: params.remove("task_id").map(parse_id).transpose()?,
        }
    } else if let CollectionRoute::Agent(id) = route {
        TaskCollection::Agent {
            agent_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::AgentChildren(id) = route {
        TaskCollection::AgentChildren {
            agent_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::AgentSessions(id) = route {
        TaskCollection::AgentSessions {
            agent_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::AgentSession(agent, session) = route {
        TaskCollection::AgentSession {
            agent_id: *agent.as_bytes(),
            session_id: *session.as_bytes(),
        }
    } else if let CollectionRoute::Agents = route {
        TaskCollection::Agents {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
        }
    } else if matches!(route, CollectionRoute::Knowledge) {
        let kind = params.remove("kind");
        if let Some(kind) = kind
            && aw_domain::knowledge::parse_kind(kind).is_none()
        {
            return Err(invalid);
        }
        let status = params.remove("status");
        if !matches!(
            status,
            None | Some("draft" | "proposed" | "active" | "superseded" | "rejected")
        ) {
            return Err(invalid);
        }
        TaskCollection::Knowledge {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
            kind: kind.map(str::to_owned),
            status: status.map(str::to_owned),
            oldest: match params.remove("sort") {
                None | Some("default") => false,
                Some("oldest") => true,
                _ => return Err(invalid),
            },
        }
    } else if matches!(route, CollectionRoute::Search) {
        let query = percent_decode(params.remove("q").ok_or(invalid)?)?;
        if !(1..=200).contains(&query.chars().count()) || query.contains('\0') {
            return Err(invalid);
        }
        let kind = params.remove("kind").map(percent_decode).transpose()?;
        if let Some(kind) = kind.as_deref()
            && !matches!(kind, "task" | "knowledge" | "artifact")
            && aw_domain::knowledge::parse_kind(kind).is_none()
        {
            return Err(invalid);
        }
        TaskCollection::Search {
            query,
            kind,
            project_id: params.remove("project_id").map(parse_id).transpose()?,
        }
    } else if let CollectionRoute::Checkpoints(id) = route {
        TaskCollection::Checkpoints {
            task_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::Checkpoint(task, checkpoint) = route {
        TaskCollection::Checkpoint {
            task_id: *task.as_bytes(),
            checkpoint_id: *checkpoint.as_bytes(),
        }
    } else if let CollectionRoute::ArtifactUpload(id) = route {
        TaskCollection::ArtifactUpload {
            upload_id: *id.as_bytes(),
        }
    } else if matches!(route, CollectionRoute::Folders) {
        TaskCollection::Folders {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
        }
    } else if matches!(route, CollectionRoute::Artifacts) {
        TaskCollection::Artifacts {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
            task_id: params.remove("task_id").map(parse_id).transpose()?,
        }
    } else if let CollectionRoute::Artifact(id) = route {
        TaskCollection::Artifact {
            artifact_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::ArtifactVersions(id) = route {
        TaskCollection::ArtifactVersions {
            artifact_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::KnowledgeVersions(id) = route {
        TaskCollection::KnowledgeVersions {
            knowledge_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::Results(id) = route {
        TaskCollection::Results {
            task_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::Recoveries(id) = route {
        TaskCollection::Recoveries {
            task_id: *id.as_bytes(),
        }
    } else if let CollectionRoute::Reviews(id) = route {
        TaskCollection::Reviews {
            task_id: *id.as_bytes(),
        }
    } else {
        let status = params.remove("status");
        if !matches!(
            status,
            None | Some(
                "todo"
                    | "waiting_dependency"
                    | "claimed"
                    | "working"
                    | "blocked"
                    | "review"
                    | "done"
                    | "failed"
                    | "cancelled"
                    | "worker_lost"
                    | "available_for_recovery"
            )
        ) {
            return Err(invalid);
        }
        TaskCollection::Tasks {
            project_id: params.remove("project_id").map(parse_id).transpose()?,
            status: status.map(str::to_owned),
            agent_id: params.remove("agent_id").map(parse_id).transpose()?,
            oldest: match params.remove("sort") {
                None | Some("default") => false,
                Some("oldest") => true,
                _ => return Err(invalid),
            },
        }
    };
    let (limit, cursor) = if matches!(
        route,
        CollectionRoute::Project(_)
            | CollectionRoute::Artifact(_)
            | CollectionRoute::ArtifactUpload(_)
            | CollectionRoute::Checkpoint(..)
            | CollectionRoute::Agent(_)
            | CollectionRoute::AgentSession(..)
            | CollectionRoute::Message(_)
    ) {
        (1, None)
    } else {
        let limit = page_limit(
            params
                .remove("limit")
                .map(str::parse)
                .transpose()
                .map_err(|_| invalid)?,
        )?;
        (limit, params.remove("page_cursor").map(str::to_owned))
    };
    if !params.is_empty() {
        return Err(invalid);
    }
    Ok(ListTaskPage {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        target,
        limit,
        cursor,
        cursor_key: cursor_key(state)?,
        incarnation: *state
            .identity
            .incarnation()
            .ok_or(TaskFailure::Unavailable)?
            .as_bytes(),
    })
}

async fn authorized_read(
    state: &health::HubState,
    headers: &HeaderMap,
) -> Result<(String, Proof), Response> {
    let prepared = identity::prepare(state, headers)?;
    let caller = match identity::authenticate(state, headers, false).await {
        Ok(caller) => caller,
        Err(error) => return Err(identity::fail(&prepared.request_id, error)),
    };
    let proof = match proof_of(&caller, headers) {
        Ok(proof) => proof,
        Err(error) => return Err(task_fail(&prepared.request_id, error)),
    };
    Ok((prepared.request_id, proof))
}

async fn list_ready(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match authorized_read(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match query_param(&uri, "limit")
        .map(|value| value.parse())
        .transpose()
    {
        Ok(value) => match page_limit(value) {
            Ok(value) => value,
            Err(error) => return task_fail(&request_id, error),
        },
        Err(_) => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    let project_id = match query_param(&uri, "project_id").map(|value| Uuid::parse_str(&value)) {
        Some(Ok(id)) => Some(*id.as_bytes()),
        Some(Err(_)) => return task_fail(&request_id, TaskFailure::InvalidRequest),
        None => None,
    };
    let agent_id = match query_param(&uri, "agent_id").map(|value| Uuid::parse_str(&value)) {
        Some(Ok(id)) => Some(*id.as_bytes()),
        Some(Err(_)) => return task_fail(&request_id, TaskFailure::InvalidRequest),
        None => None,
    };
    into_response(
        &request_id,
        state
            .tasks
            .list_ready(ListReady {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                project_id,
                agent_id,
                limit,
                cursor: query_param(&uri, "page_cursor"),
            })
            .await,
    )
}

#[derive(Deserialize)]
struct DependencyBody {
    expected_revision: String,
    predecessor_task_ids: Vec<Uuid>,
}

async fn replace_dependencies(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<DependencyBody>,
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
            .replace_dependencies(ReplaceDependencies {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                predecessors: body
                    .predecessor_task_ids
                    .iter()
                    .map(|id| *id.as_bytes())
                    .collect(),
            })
            .await,
    )
}

#[derive(Deserialize)]
struct AssignBody {
    expected_revision: String,
    assignee_principal_id: Option<Uuid>,
}

async fn assign_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<AssignBody>,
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
            .assign_task(AssignTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                assignee: body.assignee_principal_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

#[derive(Deserialize)]
struct HoldBody {
    expected_revision: String,
    reason: String,
    lease_disposition: String,
}

async fn hold_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<HoldBody>,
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
            .hold_task(HoldTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                reason: body.reason,
                disposition: body.lease_disposition,
            })
            .await,
    )
}

#[derive(Deserialize)]
struct ReasonBody {
    expected_revision: String,
    reason: String,
}

async fn resume_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ReasonBody>,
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
            .resume_task(ResumeTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn list_conflicts(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match authorized_read(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match query_param(&uri, "limit")
        .map(|value| value.parse())
        .transpose()
    {
        Ok(value) => match page_limit(value) {
            Ok(value) => value,
            Err(error) => return task_fail(&request_id, error),
        },
        Err(_) => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    let project_id = match query_param(&uri, "project_id").map(|value| Uuid::parse_str(&value)) {
        Some(Ok(id)) => Some(*id.as_bytes()),
        Some(Err(_)) => return task_fail(&request_id, TaskFailure::InvalidRequest),
        None => None,
    };
    let task_filter = match query_param(&uri, "task_id").map(|value| Uuid::parse_str(&value)) {
        Some(Ok(id)) => Some(*id.as_bytes()),
        Some(Err(_)) => return task_fail(&request_id, TaskFailure::InvalidRequest),
        None => None,
    };
    into_response(
        &request_id,
        state
            .tasks
            .list_conflicts(ListConflicts {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                project_id,
                task_id: task_filter,
                limit,
                cursor: query_param(&uri, "page_cursor"),
            })
            .await,
    )
}

#[derive(Deserialize)]
struct ReleaseBody {
    expected_revision: String,
    reason: String,
    #[serde(default)]
    ownership: Option<OwnershipBody>,
}

async fn list_task_locks(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match authorized_read(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match query_param(&uri, "limit")
        .map(|value| value.parse())
        .transpose()
    {
        Ok(value) => match page_limit(value) {
            Ok(value) => value,
            Err(error) => return task_fail(&request_id, error),
        },
        Err(_) => return task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    into_response(
        &request_id,
        state
            .tasks
            .list_task_locks(ListTaskLocks {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                limit,
                cursor: query_param(&uri, "page_cursor"),
            })
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AcquireBody {
    ownership: OwnershipBody,
    expected_revision: String,
    resources: Vec<ResourceBody>,
    #[serde(default)]
    override_id: Option<Uuid>,
}

async fn acquire_task_locks(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<AcquireBody>,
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
    if body.resources.is_empty() || body.resources.len() > 100 {
        return task_fail(&request_id, TaskFailure::InvalidRequest);
    }
    into_response(
        &request_id,
        state
            .tasks
            .acquire_task_locks(AcquireTaskLocks {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                ownership,
                resources: declarations(body.resources),
                override_id: body.override_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn release_lock(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, resource_lock_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<ReleaseBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_revision = match parse_revision(&body.expected_revision) {
        Ok(value) => value,
        Err(error) => return task_fail(&request_id, error),
    };
    let ownership = match body.ownership {
        Some(ownership) => match ownership_of(&ownership) {
            Ok(value) => Some(value),
            Err(error) => return task_fail(&request_id, error),
        },
        None => None,
    };
    into_response(
        &request_id,
        state
            .tasks
            .release_lock(ReleaseLock {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                lock_id: *resource_lock_id.as_bytes(),
                expected_revision,
                reason: body.reason,
                ownership,
            })
            .await,
    )
}

#[derive(Deserialize)]
struct OverrideBody {
    expected_revision: String,
    reason: String,
    task_id: Uuid,
}

async fn override_conflict(
    State(state): State<health::HubState>,
    Path((workspace_id, conflict_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<OverrideBody>,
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
            .override_conflict(OverrideConflict {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                conflict_id: *conflict_id.as_bytes(),
                expected_revision,
                task_id: *body.task_id.as_bytes(),
                reason: body.reason,
            })
            .await,
    )
}

#[derive(Deserialize)]
struct RenewBody {
    ownership: OwnershipBody,
    expected_lease_revision: String,
}

#[derive(Deserialize)]
struct CheckpointBody {
    ownership: OwnershipBody,
    expected_revision: String,
    completed: Vec<String>,
    current: String,
    remaining: Vec<String>,
    dirty_state: String,
    #[serde(default)]
    blocker: Option<String>,
    #[serde(default)]
    git: Option<serde_json::Value>,
    #[serde(default)]
    patch: Option<serde_json::Value>,
    #[serde(default)]
    artifacts: Vec<serde_json::Value>,
    #[serde(default)]
    context_refs: Vec<serde_json::Value>,
    #[serde(default)]
    unfinished_external_operation_ids: Vec<String>,
}

#[derive(Deserialize)]
struct LeaseReleaseBody {
    ownership: OwnershipBody,
    expected_revision: String,
    reason: String,
    #[serde(default)]
    checkpoint_id: Option<Uuid>,
}

fn cursor_key(state: &health::HubState) -> Result<[u8; 32], TaskFailure> {
    state
        .identity
        .event_cursor_key()
        .map_err(|_| TaskFailure::Unavailable)
}

async fn renew_lease(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, lease_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<RenewBody>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected_lease_revision = match parse_revision(&body.expected_lease_revision) {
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
            .renew_lease(RenewLease {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                lease_id: *lease_id.as_bytes(),
                expected_lease_revision,
                ownership,
            })
            .await,
    )
}

async fn save_checkpoint(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<CheckpointBody>,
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
    let evidence_refs = body.git.is_some()
        || body.patch.is_some()
        || !body.artifacts.is_empty()
        || !body.context_refs.is_empty()
        || !body.unfinished_external_operation_ids.is_empty();
    into_response(
        &request_id,
        state
            .tasks
            .save_checkpoint(SaveCheckpoint {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                ownership,
                completed: body.completed,
                current: body.current,
                remaining: body.remaining,
                dirty_state: body.dirty_state,
                blocker: body.blocker,
                evidence_refs,
            })
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffBody {
    ownership: OwnershipBody,
    expected_revision: String,
    checkpoint_id: Uuid,
    reason: String,
    #[serde(default)]
    recipient_principal_id: Option<Uuid>,
}

async fn handoff_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<HandoffBody>,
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
            .handoff_task(HandoffTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision,
                ownership,
                checkpoint_id: *body.checkpoint_id.as_bytes(),
                reason: body.reason,
                recipient_principal_id: body.recipient_principal_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn release_lease(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, lease_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<LeaseReleaseBody>,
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
            .release_lease(ReleaseLease {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                lease_id: *lease_id.as_bytes(),
                expected_revision,
                ownership,
                reason: body.reason,
                checkpoint_id: body.checkpoint_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn get_recovery(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, recovery_id)): Path<(Uuid, Uuid, Uuid)>,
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
            .get_recovery(ReadRecovery {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                recovery_id: *recovery_id.as_bytes(),
            })
            .await,
    )
}

async fn event_snapshot(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if query_param(&uri, "projection").as_deref() != Some("task") {
        return task_fail(&prepared.request_id, TaskFailure::InvalidRequest);
    }
    let task_id = match query_param(&uri, "task_id").and_then(|value| Uuid::parse_str(&value).ok())
    {
        Some(task_id) => task_id,
        None => return task_fail(&prepared.request_id, TaskFailure::InvalidRequest),
    };
    let caller = match identity::authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    let cursor_key = match cursor_key(&state) {
        Ok(key) => key,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    into_response(
        &prepared.request_id,
        state
            .tasks
            .event_snapshot(EventSnapshot {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                cursor_key,
            })
            .await,
    )
}

#[allow(clippy::type_complexity)]
async fn poll_events(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if query_param(&uri, "projection").as_deref() != Some("task") {
        return task_fail(&prepared.request_id, TaskFailure::InvalidRequest);
    }
    let task_id = match query_param(&uri, "task_id").and_then(|value| Uuid::parse_str(&value).ok())
    {
        Some(task_id) => task_id,
        None => return task_fail(&prepared.request_id, TaskFailure::InvalidRequest),
    };
    let caller = match identity::authenticate(&state, &headers, false).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match proof_of(&caller, &headers) {
        Ok(proof) => proof,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    let cursor_key = match cursor_key(&state) {
        Ok(key) => key,
        Err(error) => return task_fail(&prepared.request_id, error),
    };
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    into_response(
        &prepared.request_id,
        state
            .tasks
            .poll_events(EventPoll {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                task_id: *task_id.as_bytes(),
                cursor: query_param(&uri, "cursor"),
                last_event_id,
                cursor_key,
            })
            .await,
    )
}

pub(crate) async fn read_preface(
    state: &health::HubState,
    headers: &HeaderMap,
) -> Result<(String, Proof), Response> {
    read_preface_for_workspace(state, headers, None).await
}

async fn read_preface_for_workspace(
    state: &health::HubState,
    headers: &HeaderMap,
    workspace: Option<Uuid>,
) -> Result<(String, Proof), Response> {
    let (request_id, proof, _) =
        read_preface_for_workspace_with_caller(state, headers, workspace).await?;
    Ok((request_id, proof))
}

async fn read_preface_for_workspace_with_caller(
    state: &health::HubState,
    headers: &HeaderMap,
    workspace: Option<Uuid>,
) -> Result<(String, Proof, Caller), Response> {
    let prepared = identity::prepare(state, headers)?;
    let caller = match identity::authenticate(state, headers, false).await {
        Ok(caller) => caller,
        Err(error) => return Err(identity::fail(&prepared.request_id, error)),
    };
    // Check only an already authenticated credential's binding, without
    // consulting the existence or state of the requested foreign workspace.
    if let (Some(requested), Caller::Bearer { workspace_id, .. }) = (workspace, &caller)
        && requested.as_bytes() != workspace_id
    {
        return Err(task_fail(&prepared.request_id, TaskFailure::NotFound));
    }
    let proof = match proof_of(&caller, headers) {
        Ok(proof) => proof,
        Err(error) => return Err(task_fail(&prepared.request_id, error)),
    };
    Ok((prepared.request_id, proof, caller))
}

pub(crate) async fn csrf_preface(
    state: &health::HubState,
    headers: &HeaderMap,
) -> Result<(String, Proof), Response> {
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
    Ok((prepared.request_id, proof))
}

pub(crate) async fn mutation_preface(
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
