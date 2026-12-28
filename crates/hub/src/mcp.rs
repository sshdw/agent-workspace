//! Bearer-only, stateless HTTP MCP prototype for a disposable loopback fixture.
//! The ordinary Hub does not mount it. Never use this with live data.
//! Tool calls reuse the ordinary REST handlers instead of adding domain policy.
//!
//! SDK seam: rmcp 3.12.0, modelcontextprotocol/rust-sdk e81f924,
//! crates/rmcp/src/transport/streamable_http_server/tower.rs (StreamableHttpService).
//! The upstream distribution is Apache-2.0 with legacy MIT contributions.

mod schema;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use aw_application::{
    identity::IdentityError,
    operation::OperationKind,
    task::{Negotiate, Proof, ProofClass, TaskConflict, TaskFailure, TaskStore},
};
use aw_persistence::task::disclosure::{Admission, McpErrorScope, McpReceiptLookup, McpTarget};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post_service,
};
use rmcp::{
    RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientJsonRpcMessage, ErrorCode,
        ErrorData, JsonRpcError, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        RequestId, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
    },
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    disclosure::{self, MAX_JSON},
    health::{self, HubState, VERSION, VERSION_HEADER},
    identity::{self, Caller},
    task,
};

const MAX_TOOL_ENVELOPE: usize = MAX_JSON - 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MCP_VERSION: &str = "2025-11-25";
const MCP_HEADER: &str = "mcp-protocol-version";
const TEST_HOST: &str = "hub.example.test";
const TEST_ORIGIN: &str = "https://hub.example.test";
const WORKSPACE_READ: &str = "workspace.read";
const VERSION_VALUE: HeaderValue = HeaderValue::from_static(VERSION);
const ID_KEY: HeaderName = HeaderName::from_static("idempotency-key");

#[derive(Clone)]
struct Mcp {
    hub: HubState,
    catalog: Arc<Vec<Binding>>,
    in_flight: Arc<tokio::sync::Semaphore>,
    limits: Arc<Mutex<Limits>>,
}

#[derive(Default)]
struct Limits {
    principals: HashMap<([u8; 16], [u8; 16]), Bucket>,
    workspaces: HashMap<[u8; 16], Bucket>,
}

struct Bucket {
    remaining: f64,
    updated_at: Instant,
}

fn bucket<K: Eq + std::hash::Hash>(
    entries: &mut HashMap<K, Bucket>,
    key: K,
    burst: usize,
    now: Instant,
) -> Option<&mut Bucket> {
    // Bound state and discard only buckets that would have fully refilled.
    if entries.len() >= 4096 && !entries.contains_key(&key) {
        entries.retain(|_, b| now.saturating_duration_since(b.updated_at).as_secs() < 60);
        if entries.len() >= 4096 {
            return None;
        }
    }
    let burst = burst as f64;
    let bucket = entries.entry(key).or_insert(Bucket {
        remaining: burst,
        updated_at: now,
    });
    let restored = now
        .saturating_duration_since(bucket.updated_at)
        .as_secs_f64()
        * burst
        / 60.0;
    bucket.remaining = (bucket.remaining + restored).min(burst);
    bucket.updated_at = now;
    Some(bucket)
}

impl Limits {
    fn admit(&mut self, workspace: [u8; 16], principal: [u8; 16]) -> bool {
        let now = Instant::now();
        let Some(principal) = bucket(&mut self.principals, (workspace, principal), 120, now) else {
            return false;
        };
        let Some(workspace) = bucket(&mut self.workspaces, workspace, 600, now) else {
            return false;
        };
        if principal.remaining < 1.0 || workspace.remaining < 1.0 {
            return false;
        }
        principal.remaining -= 1.0;
        workspace.remaining -= 1.0;
        true
    }
}

#[derive(Clone)]
struct Admitted {
    request_id: String,
    workspace: [u8; 16],
    permitted: HashSet<String>,
    disclosure_admission: Admission,
    // This request's actual dispatched tool binds its output before SDK serialization.
    target: Arc<OnceLock<McpTarget>>,
}

#[derive(Clone, Copy)]
enum Operation {
    Negotiate,
    ReadReceipt,
    Claim,
    GetTask,
    Publish,
    Start,
}

const OPERATIONS: &[(&str, &str, &str, Operation)] = &[
    (
        "aw.capabilities.negotiate",
        "negotiateClient",
        WORKSPACE_READ,
        Operation::Negotiate,
    ),
    (
        "aw.operations.get",
        "getOperation",
        "operations.read",
        Operation::ReadReceipt,
    ),
    (
        "aw.tasks.claim",
        "claimTask",
        "tasks.claim",
        Operation::Claim,
    ),
    ("aw.tasks.get", "getTask", "tasks.read", Operation::GetTask),
    (
        "aw.tasks.result",
        "publishTaskResult",
        "tasks.result",
        Operation::Publish,
    ),
    (
        "aw.tasks.start",
        "startTask",
        "tasks.update",
        Operation::Start,
    ),
];

struct Binding {
    scope: &'static str,
    operation: Operation,
    tool: Tool,
}

fn allows_fixture(listen: SocketAddr, origin: Option<&str>) -> bool {
    listen == SocketAddr::from(([127, 0, 0, 1], 0)) && origin == Some(TEST_ORIGIN)
}

pub(super) fn fixture_routes(
    hub: HubState,
    listen: SocketAddr,
) -> Result<Router<HubState>, &'static str> {
    if !allows_fixture(listen, hub.identity.trusted_origin()) {
        return Ok(Router::new());
    }
    let schemas = schema::Schemas::load()?;
    let catalog = OPERATIONS
        .iter()
        .map(|(name, operation_id, scope, operation)| {
            let (input, output) = schemas.get(name, operation_id)?;
            let description = input
                .get("description")
                .and_then(Value::as_str)
                .ok_or("the MCP tool is missing a description")?;
            let mut tool = Tool::new(*name, description.to_owned(), Arc::new(input));
            tool.output_schema = Some(Arc::new(output));
            Ok(Binding {
                scope,
                operation: *operation,
                tool,
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;

    let state = Mcp {
        hub,
        catalog: Arc::new(catalog),
        in_flight: Arc::new(tokio::sync::Semaphore::new(32)),
        limits: Arc::new(Mutex::new(Limits::default())),
    };
    let factory = state.clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_JSON)
        .with_allowed_hosts([TEST_HOST])
        .with_allowed_origins([TEST_ORIGIN])
        .enforce_origin_validation();
    let service = StreamableHttpService::new(
        move || Ok(factory.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    Ok(Router::new()
        .route("/mcp", post_service(service))
        .route_layer(middleware::from_fn_with_state(state, ingress)))
}

async fn ingress(State(state): State<Mcp>, request: Request, next: Next) -> Response {
    let request_id = health::request_id(&state.hub);
    if request.method() != axum::http::Method::POST {
        let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return with_version(response, &request_id);
    }
    let Ok(_permit) = state.in_flight.clone().try_acquire_owned() else {
        return rate_limited(&request_id);
    };
    let response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        guarded_request(&state, &request_id, request, next),
    )
    .await
    .unwrap_or_else(|_| task::task_fail(&request_id, TaskFailure::Unavailable));
    with_version(response, &request_id)
}

#[allow(clippy::too_many_lines)]
async fn guarded_request(state: &Mcp, request_id: &str, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let headers = &parts.headers;
    if !trusted_edge(headers, TEST_ORIGIN, TEST_HOST) {
        return identity::fail(request_id, IdentityError::OriginRejected);
    }
    if let Err(error) = health::negotiate(headers) {
        return error.response(request_id);
    }
    if headers.contains_key(header::COOKIE)
        || headers.contains_key("x-aw-csrf")
        || headers.get_all(header::AUTHORIZATION).iter().count() > 1
        || headers.contains_key("mcp-session-id")
    {
        return identity::fail(request_id, IdentityError::InvalidRequest);
    }
    let Some(proof_hex) = identity::bearer_proof(headers) else {
        let error = if headers.contains_key(header::AUTHORIZATION) {
            IdentityError::InvalidCredential
        } else {
            IdentityError::AuthenticationRequired
        };
        return identity::fail(request_id, error);
    };
    if !proof_hex
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return identity::fail(request_id, IdentityError::InvalidCredential);
    }
    let caller = match identity::authenticate(&state.hub, headers, false).await {
        Ok(Caller::Bearer {
            workspace_id,
            principal_id,
            ..
        }) => (workspace_id, principal_id),
        Ok(Caller::Human { .. }) => {
            return identity::fail(request_id, IdentityError::PermissionDenied);
        }
        Err(error) => return identity::fail(request_id, error),
    };
    if !state
        .limits
        .lock()
        .is_ok_and(|mut limits| limits.admit(caller.0, caller.1))
    {
        return rate_limited(request_id);
    }
    let proof = Proof {
        class: ProofClass::Bearer,
        hex: proof_hex,
        request_id: None,
    };
    let admission = match state
        .hub
        .tasks
        .admit_mcp(Uuid::from_bytes(caller.0), &proof)
        .await
    {
        Ok(admission) => admission,
        Err(error) => return task::task_fail(request_id, error),
    };
    // The canonical negotiation operation checks current workspace membership,
    // token ceiling, and workspace.read for the bound principal.
    let permitted = match state
        .hub
        .tasks
        .negotiate(Negotiate {
            proof,
            workspace_id: caller.0,
            versions: vec![VERSION.to_owned()],
            capabilities: state
                .catalog
                .iter()
                .map(|tool| tool.scope.to_owned())
                .collect(),
        })
        .await
    {
        Ok((reports, _)) => reports
            .into_iter()
            .filter(|report| report.permitted && report.status == "available")
            .map(|report| report.name)
            .collect(),
        Err(error) => return task::task_fail(request_id, error),
    };
    if !supported_media(headers) {
        return identity::fail(request_id, IdentityError::MediaType);
    }
    if !accepts_response_types(headers) {
        return invalid_accept(request_id);
    }
    let bytes = match to_bytes(body, MAX_JSON).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return ingress_error(
                request_id,
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "The MCP message exceeds the body limit or is incomplete.",
            );
        }
    };
    let body = match schema::unique_json(&bytes) {
        Ok(Value::Object(body)) => body,
        Ok(_) => {
            return rpc_error(
                None,
                ErrorData::invalid_request("Expected one request object.", None),
            );
        }
        Err(err) if err.is_data() => {
            return rpc_error(
                None,
                ErrorData::invalid_request("Invalid request fields.", None),
            );
        }
        Err(_) => return rpc_error(None, ErrorData::parse_error("Malformed JSON.", None)),
    };
    let Some(method) = body.get("method").and_then(Value::as_str) else {
        return rpc_error(
            None,
            ErrorData::invalid_request("Invalid JSON-RPC request.", None),
        );
    };
    let id = body
        .get("id")
        .and_then(|v| serde_json::from_value::<RequestId>(v.clone()).ok());
    let notification = method.starts_with("notifications/");
    if !(1..=200).contains(&method.chars().count())
        || body.get("params").is_some_and(|params| !params.is_object())
        || body.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || body
            .keys()
            .any(|k| !matches!(k.as_str(), "jsonrpc" | "id" | "method" | "params"))
        || (notification && body.contains_key("id"))
        || (!notification && id.is_none())
    {
        if notification && !body.contains_key("id") {
            return identity::fail(request_id, IdentityError::InvalidRequest);
        }
        return rpc_error(
            None,
            ErrorData::invalid_request("Invalid JSON-RPC request.", None),
        );
    }
    let mut versions = headers.get_all(MCP_HEADER).iter();
    let version = versions.next();
    if versions.next().is_some()
        || version.is_some_and(|v| v != MCP_VERSION)
        || (method != "initialize" && version.is_none())
    {
        return ingress_error(
            request_id,
            StatusCode::BAD_REQUEST,
            // MCP protocol headers use HTTP 400; Workspace X-AW-Version
            // negotiation is handled separately above.
            "version_invalid",
            "Use the initialized MCP protocol version.",
        );
    }
    if !matches!(
        method,
        "initialize"
            | "ping"
            | "tools/list"
            | "tools/call"
            | "notifications/initialized"
            | "notifications/cancelled"
    ) {
        return if notification {
            StatusCode::ACCEPTED.into_response()
        } else {
            rpc_error(
                id,
                ErrorData::new(ErrorCode::METHOD_NOT_FOUND, "Method not found.", None),
            )
        };
    }
    let tool_call = method == "tools/call";
    if serde_json::from_value::<ClientJsonRpcMessage>(Value::Object(body)).is_err() {
        if notification {
            return identity::fail(request_id, IdentityError::InvalidRequest);
        }
        return rpc_error(
            id,
            ErrorData::invalid_params("Invalid MCP request parameters.", None),
        );
    }
    if let Some(value) = parts.headers.get_mut(header::AUTHORIZATION) {
        value.set_sensitive(true);
    }
    let target = Arc::new(OnceLock::new());
    parts.extensions.insert(Admitted {
        request_id: request_id.to_owned(),
        workspace: caller.0,
        permitted,
        disclosure_admission: admission.clone(),
        target: target.clone(),
    });
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    let response = normalize_sdk_response(request_id, response);
    if response.status() != StatusCode::OK {
        return response;
    }
    // Wrap only the outermost, fully serialized SDK message. Collecting the
    // inner REST body or producing an SDK result is not a transport handoff.
    let Ok(bytes) = to_bytes(response.into_body(), MAX_JSON).await else {
        return task::task_fail(request_id, TaskFailure::Unavailable);
    };
    let target = match target.get() {
        Some(target) => *target,
        None if !tool_call => McpTarget::Workspace,
        // Protocol errors may precede dispatch. A successful tool response
        // without its server-selected target must never fall back to workspace ACL.
        None if serde_json::from_slice::<Value>(&bytes)
            .is_ok_and(|value| value.get("error").is_some() && value.get("result").is_none()) =>
        {
            McpTarget::Workspace
        }
        None => return task::task_fail(request_id, TaskFailure::Unavailable),
    };
    disclosure::json(admission.for_mcp(target), bytes)
        .unwrap_or_else(|error| task::task_fail(request_id, error))
}

fn normalize_sdk_response(request_id: &str, response: Response) -> Response {
    match response.status() {
        StatusCode::ACCEPTED => response,
        StatusCode::OK
            if response
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|media| media == "application/json") =>
        {
            response
        }
        // The SDK may reject transport headers for an otherwise well-formed envelope.
        // Do not return SDK diagnostics, which are not canonical Workspace ingress errors.
        StatusCode::BAD_REQUEST => identity::fail(request_id, IdentityError::InvalidRequest),
        StatusCode::FORBIDDEN => identity::fail(request_id, IdentityError::OriginRejected),
        StatusCode::NOT_ACCEPTABLE => invalid_accept(request_id),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => identity::fail(request_id, IdentityError::MediaType),
        StatusCode::PAYLOAD_TOO_LARGE => ingress_error(
            request_id,
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "The MCP message exceeds the body limit.",
        ),
        _ => task::task_fail(request_id, TaskFailure::Unavailable),
    }
}

fn trusted_edge(headers: &HeaderMap, origin: &str, authority: &str) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let mut origins = headers.get_all(header::ORIGIN).iter();
    hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h.eq_ignore_ascii_case(authority))
        && hosts.next().is_none()
        && origins.next().is_none_or(|value| value == origin)
        && origins.next().is_none()
}

fn supported_media(headers: &HeaderMap) -> bool {
    let mut content = headers.get_all(header::CONTENT_TYPE).iter();
    content
        .next()
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
        })
        && content.next().is_none()
        && !headers.contains_key(header::CONTENT_ENCODING)
}

fn accepts_response_types(headers: &HeaderMap) -> bool {
    let mut json = false;
    let mut events = false;
    for value in headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
    {
        for media in value.split(',') {
            let mut attributes = media.split(';').map(str::trim);
            let Some(mime) = attributes.next() else {
                continue;
            };
            if attributes.any(|item| {
                item.split_once('=').is_some_and(|(key, value)| {
                    key.eq_ignore_ascii_case("q")
                        && !value
                            .trim()
                            .parse::<f32>()
                            .is_ok_and(|q| q > 0.0 && q <= 1.0)
                })
            }) {
                continue;
            }
            json |= mime.eq_ignore_ascii_case("application/json");
            events |= mime.eq_ignore_ascii_case("text/event-stream");
        }
    }
    json && events
}

fn with_version(response: Response, request_id: &str) -> Response {
    let mut response = health::with_headers(response, request_id);
    response.headers_mut().insert(VERSION_HEADER, VERSION_VALUE);
    response
}

fn ingress_error(request_id: &str, status: StatusCode, code: &str, message: &str) -> Response {
    identity::ok_json(
        request_id,
        status,
        json!({"error": {"code": code, "message": message, "request_id": request_id}}),
    )
}

fn invalid_accept(request_id: &str) -> Response {
    ingress_error(
        request_id,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "The MCP Accept header must include JSON and event-stream responses.",
    )
}

fn rate_limited(request_id: &str) -> Response {
    let mut response = ingress_error(
        request_id,
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "The MCP request limit was reached.",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

fn rpc_error(id: Option<RequestId>, error: ErrorData) -> Response {
    let mut body = json!(JsonRpcError::new(id, error));
    if body.get("id").is_none() {
        body["id"] = Value::Null;
    }
    Json(body).into_response()
}

impl Mcp {
    fn admitted(context: &RequestContext<RoleServer>) -> Result<(&Parts, &Admitted), ErrorData> {
        let parts = context.extensions.get::<Parts>().ok_or_else(|| {
            ErrorData::internal_error("MCP admission context is unavailable.", None)
        })?;
        let request = parts.extensions.get::<Admitted>().ok_or_else(|| {
            ErrorData::internal_error("MCP admission context is unavailable.", None)
        })?;
        Ok((parts, request))
    }
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2025_11_25])
    }

    async fn list_tools(
        &self,
        page: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if page.is_some_and(|page| page.cursor.is_some()) {
            return Err(ErrorData::invalid_params(
                "The tool list has no cursor.",
                None,
            ));
        }
        let (_, request) = Self::admitted(&context)?;
        Ok(ListToolsResult::with_all_items(
            self.catalog
                .iter()
                .filter(|tool| request.permitted.contains(tool.scope))
                .map(|tool| tool.tool.clone())
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let (parts, admitted) = Self::admitted(&context)?;
        let binding = self
            .catalog
            .iter()
            .find(|entry| entry.tool.name == request.name)
            .ok_or_else(|| ErrorData::invalid_params("Unknown MCP tool.", None))?;
        if request.input_responses.is_some() || request.request_state.is_some() {
            return Err(ErrorData::invalid_params(
                "Continuation is not supported.",
                None,
            ));
        }
        let args = Value::Object(request.arguments.unwrap_or_default());
        if !schema::matches(&args, &binding.tool.input_schema) {
            return Err(ErrorData::invalid_params(
                "Invalid MCP tool arguments.",
                None,
            ));
        }
        let workspace = argument_id(&args, "workspace_id")?;
        let (response, public_error) = if workspace.as_bytes() != &admitted.workspace {
            (
                task::task_fail(&admitted.request_id, TaskFailure::NotFound),
                true,
            )
        } else if !admitted.permitted.contains(binding.scope) {
            // This is a catalog/scope denial, before looking up any target.
            (
                task::task_fail(&admitted.request_id, TaskFailure::PermissionDenied),
                true,
            )
        } else if binding.operation.outside_fixture(&args["body"]) {
            (
                task::task_fail(
                    &admitted.request_id,
                    TaskFailure::Unprocessable("capability_unavailable"),
                ),
                true,
            )
        } else {
            let mut headers = HeaderMap::new();
            if let Some(credential) = parts.headers.get(header::AUTHORIZATION) {
                headers.insert(header::AUTHORIZATION, credential.clone());
            }
            headers.insert(VERSION_HEADER, VERSION_VALUE);
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            if let Some(key) = args.get("idempotency_key").and_then(Value::as_str) {
                headers.insert(
                    ID_KEY,
                    HeaderValue::from_str(key).map_err(invalid_arguments)?,
                );
            }
            (
                binding
                    .operation
                    .dispatch(&self.hub, workspace, headers, &args)
                    .await?,
                matches!(binding.operation, Operation::Negotiate),
            )
        };
        let succeeded = response.status().is_success();
        let bytes = to_bytes(response.into_body(), MAX_TOOL_ENVELOPE)
            .await
            .map_err(bad_result)?;
        let mut body: Value = serde_json::from_slice(&bytes).map_err(bad_result)?;
        if succeeded
            && matches!(binding.operation, Operation::Negotiate)
            && let Some(capabilities) = body.get_mut("capabilities").and_then(Value::as_object_mut)
        {
            for (name, report) in capabilities {
                if report["status"] == "available"
                    && !self.catalog.iter().any(|tool| tool.scope == name)
                {
                    report["status"] = json!("unsupported");
                    report["reason"] =
                        json!("No operation exposes this capability over this MCP profile.");
                }
            }
        }
        let (payload, target, succeeded) =
            if succeeded && matches!(binding.operation, Operation::ReadReceipt) {
                match bind_receipt_lookup(&admitted.disclosure_admission, &args, &body).await {
                    Some(McpReceiptLookup::Live(target)) => {
                        // operations.read plus task visibility does not prove
                        // access to the underlying rejection code.
                        body.as_object_mut()
                            .ok_or_else(|| bad_result(()))?
                            .remove("outcome_code");
                        (json!({"data": body}), target, true)
                    }
                    Some(McpReceiptLookup::Expired(target)) => (
                        tool_error_payload("idempotency_expired", &admitted.request_id),
                        target,
                        false,
                    ),
                    None => (
                        tool_error_payload("not_found", &admitted.request_id),
                        McpTarget::Workspace,
                        false,
                    ),
                }
            } else if succeeded {
                let target = binding.operation.target(&args, &body)?;
                (json!({"data": body}), target, true)
            } else {
                let code = body
                    .pointer("/error/code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| bad_result(()))?;
                let (code, target) = if public_error || code == "not_found" {
                    (code, McpTarget::Workspace)
                } else if let Some(scope) = binding.operation.error_scope(&args, code)? {
                    match admitted.disclosure_admission.bind_mcp_error(scope).await {
                        Ok(target) => (code, target),
                        Err(_) => ("not_found", McpTarget::Workspace),
                    }
                } else {
                    // Unknown or cross-resource error metadata has no supported
                    // proof. Conceal it exactly like a missing target.
                    ("not_found", McpTarget::Workspace)
                };
                (
                    tool_error_payload(code, &admitted.request_id),
                    target,
                    false,
                )
            };
        admitted.target.set(target).map_err(bad_result)?;
        let output = binding
            .tool
            .output_schema
            .as_ref()
            .ok_or_else(|| bad_result(()))?;
        if !schema::matches(&payload, output) {
            return Err(bad_result(()));
        }
        let result = if succeeded {
            CallToolResult::structured(payload)
        } else {
            CallToolResult::structured_error(payload)
        };
        if serde_json::to_vec(&result).map_err(bad_result)?.len() > MAX_TOOL_ENVELOPE {
            return Err(ErrorData::internal_error(
                "The MCP response exceeds its output limit.",
                None,
            ));
        }
        Ok(result.into())
    }
}

async fn bind_receipt_lookup(
    admission: &Admission,
    args: &Value,
    body: &Value,
) -> Option<McpReceiptLookup> {
    let target = &body["target"];
    if target["kind"] != "task" {
        return None;
    }
    let operation_id = argument_id(args, "operation_id").ok()?;
    let task_id = argument_id(target, "id").ok()?;
    let project_id = argument_id(target, "project_id").ok()?;
    let kind = body["operation_type"].as_str()?;
    admission
        .bind_mcp_lookup(operation_id, task_id, project_id, kind)
        .await
        .ok()
}

fn tool_error_payload(code: &str, request_id: &str) -> Value {
    json!({"error": {
        "code": code,
        "message": "The Hub rejected the requested operation.",
        "request_id": request_id,
    }})
}

fn invalid_arguments(_: impl Sized) -> ErrorData {
    ErrorData::invalid_params("Invalid MCP tool arguments.", None)
}

fn bad_result(_: impl Sized) -> ErrorData {
    ErrorData::internal_error(
        "The Hub operation did not produce a valid MCP result.",
        None,
    )
}

fn argument_id(args: &Value, name: &str) -> Result<Uuid, ErrorData> {
    args.get(name)
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok().filter(|id| id.to_string() == s))
        .ok_or_else(|| invalid_arguments(()))
}

fn argument_body<T: DeserializeOwned>(args: &Value) -> Result<Json<T>, ErrorData> {
    serde_json::from_value(args["body"].clone())
        .map(Json)
        .map_err(invalid_arguments)
}

impl Operation {
    fn mutation_kind(self) -> Option<OperationKind> {
        match self {
            Self::Claim => Some(OperationKind::ClaimTask),
            Self::Start => Some(OperationKind::StartTask),
            Self::Publish => Some(OperationKind::PublishResult),
            _ => None,
        }
    }

    fn outside_fixture(self, body: &Value) -> bool {
        match self {
            // The approved fixture does not bind optional context or resources for claims.
            Self::Claim => {
                ["override_id", "recovery_id", "context_version"]
                    .iter()
                    .any(|key| body.get(key).is_some())
                    || body["resource_set"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
            }
            Self::Start => body.get("reason").is_some(),
            Self::Publish => {
                body.get("git").is_some()
                    || ["artifacts", "evidence"]
                        .iter()
                        .any(|key| body[key].as_array().is_some_and(|a| !a.is_empty()))
            }
            _ => false,
        }
    }

    fn error_scope(self, args: &Value, code: &str) -> Result<Option<McpErrorScope>, ErrorData> {
        let mutation_kind = self.mutation_kind();
        if matches!(self, Self::ReadReceipt) && code == "idempotency_expired" {
            return Ok(Some(McpErrorScope::ReceiptExpired {
                operation_id: argument_id(args, "operation_id")?,
                mutation: None,
            }));
        }
        let Some(kind) = mutation_kind else {
            return Ok(None);
        };
        let task_id = argument_id(args, "task_id")?;
        let operation_id = argument_id(args, "idempotency_key")?;
        let request = match code {
            "idempotency_conflict" => McpErrorScope::ReceiptMismatch {
                operation_id,
                task_id,
                kind,
            },
            "idempotency_expired" => McpErrorScope::ReceiptExpired {
                operation_id,
                mutation: Some((task_id, kind)),
            },
            code => {
                // The fixture mutation handlers persist these task-state
                // rejections. Neither transient errors nor codes with extra
                // resource scope are eligible for this receipt projection.
                let rejection = match code {
                    "revision_conflict" => TaskConflict::Revision,
                    "context_stale" => TaskConflict::ContextStale,
                    "claim_conflict" => TaskConflict::Claim,
                    "stale_fence" => TaskConflict::StaleFence,
                    "scheduling_held" => TaskConflict::SchedulingHeld,
                    "dependency_incomplete" => TaskConflict::DependencyIncomplete,
                    "invalid_transition" => TaskConflict::InvalidTransition,
                    _ => return Ok(None),
                };
                McpErrorScope::StoredRejection {
                    operation_id,
                    task_id,
                    kind,
                    rejection,
                }
            }
        };
        Ok(Some(request))
    }

    fn target(self, args: &Value, body: &Value) -> Result<McpTarget, ErrorData> {
        Ok(match self {
            Self::Negotiate => McpTarget::Workspace,
            // Lookup output must choose its disposition under current receipt proof.
            Self::ReadReceipt => return Err(bad_result(())),
            Self::GetTask => McpTarget::Task {
                task_id: argument_id(args, "task_id")?,
                project_id: argument_id(body, "project_id").map_err(bad_result)?,
            },
            Self::Claim | Self::Start | Self::Publish => McpTarget::Mutation {
                operation_id: argument_id(args, "idempotency_key")?,
                task_id: argument_id(args, "task_id")?,
                kind: self.mutation_kind().ok_or_else(|| bad_result(()))?,
            },
        })
    }

    async fn dispatch(
        self,
        hub: &HubState,
        workspace: Uuid,
        headers: HeaderMap,
        args: &Value,
    ) -> Result<Response, ErrorData> {
        let state = State(hub.clone());
        let body = &args["body"];
        Ok(match self {
            Self::Negotiate => {
                if body["client_kind"] != "mcp_http" {
                    return Err(invalid_arguments(()));
                }
                task::negotiate(state, Path(workspace), headers, argument_body(args)?).await
            }
            Self::ReadReceipt => {
                task::get_operation(
                    state,
                    Path((workspace, argument_id(args, "operation_id")?)),
                    headers,
                )
                .await
            }
            Self::GetTask => {
                task::get_task(
                    state,
                    Path((workspace, argument_id(args, "task_id")?)),
                    headers,
                )
                .await
            }
            Self::Claim => {
                task::claim_task(
                    state,
                    Path((workspace, argument_id(args, "task_id")?)),
                    headers,
                    argument_body(args)?,
                )
                .await
            }
            Self::Start => {
                task::start_task(
                    state,
                    Path((workspace, argument_id(args, "task_id")?)),
                    headers,
                    argument_body(args)?,
                )
                .await
            }
            Self::Publish => {
                task::publish_result(
                    state,
                    Path((workspace, argument_id(args, "task_id")?)),
                    headers,
                    argument_body(args)?,
                )
                .await
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_error_has_no_unscoped_fallback() {
        let args = json!({"task_id": Uuid::nil(), "idempotency_key": Uuid::nil()});
        assert!(matches!(
            Operation::Claim
                .error_scope(&args, "claim_conflict")
                .unwrap(),
            Some(McpErrorScope::StoredRejection {
                rejection: TaskConflict::Claim,
                ..
            })
        ));
        assert!(matches!(
            Operation::Claim
                .error_scope(&args, "idempotency_conflict")
                .unwrap(),
            Some(McpErrorScope::ReceiptMismatch { .. })
        ));
        assert!(
            Operation::Claim
                .error_scope(&args, "quota_blocked")
                .unwrap()
                .is_none()
        );
        let concealed = tool_error_payload("not_found", "outer");
        assert_eq!(concealed["error"]["code"], "not_found");
        assert_eq!(concealed["error"]["request_id"], "outer");
        assert!(concealed["error"].get("details").is_none());
    }

    #[test]
    fn schema_registry_pins_bindings_and_expands_local_references() {
        let schemas = schema::Schemas::load().unwrap();
        for (name, id, _, _) in OPERATIONS {
            let (input, output) = schemas.get(name, id).unwrap();
            for schema in [input, output] {
                assert!(!Value::Object(schema).to_string().contains("\"$ref\""));
            }
        }
        assert!(schemas.get("aw.tasks.claim", "startTask").is_err());
    }

    #[test]
    fn fixture_cannot_mount_on_deployment_addresses() {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        assert!(allows_fixture(local, Some(TEST_ORIGIN)));
        assert!(!allows_fixture(local, None));
        assert!(!allows_fixture(local, Some("https://operator.example.com")));
        assert!(!allows_fixture(
            SocketAddr::from(([127, 0, 0, 1], 8080)),
            Some(TEST_ORIGIN)
        ));
        assert!(!allows_fixture(
            SocketAddr::from(([192, 168, 0, 1], 0)),
            Some(TEST_ORIGIN)
        ));
    }

    #[tokio::test]
    async fn sdk_ingress_status_maps_to_the_canonical_code() {
        let request_id = "a3fc42f7-6486-4dd9-9928-c078630144d5";
        for (upstream, want_status, want_code) in [
            (
                StatusCode::BAD_REQUEST,
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
            (
                StatusCode::FORBIDDEN,
                StatusCode::FORBIDDEN,
                "origin_rejected",
            ),
            (
                StatusCode::NOT_ACCEPTABLE,
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
            (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "media_type_unsupported",
            ),
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
            ),
        ] {
            let response = normalize_sdk_response(request_id, upstream.into_response());
            assert_eq!(response.status(), want_status);
            assert_eq!(response.headers()[health::REQUEST_ID_HEADER], request_id);
            let bytes = to_bytes(response.into_body(), MAX_JSON).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"]["code"], want_code);
            assert_eq!(body["error"]["request_id"], request_id);
        }
    }

    #[test]
    fn strict_host_origin_and_media_checks() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("hub.example.test"));
        assert!(trusted_edge(
            &headers,
            "https://hub.example.test",
            "hub.example.test"
        ));
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("https://hub.example.test"),
        );
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("https://elsewhere.example.test"),
        );
        assert!(!trusted_edge(
            &headers,
            "https://hub.example.test",
            "hub.example.test"
        ));
        headers.remove(header::ORIGIN);
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream;q=0"),
        );
        assert!(!accepts_response_types(&headers));
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        assert!(accepts_response_types(&headers));
    }
}
