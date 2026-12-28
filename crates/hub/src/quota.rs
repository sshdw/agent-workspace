//! Quota HTTP routes. Server-side permissions match the task and knowledge routes.

use aw_application::quota::{
    CreateAlertRule, CreateBudget, CreatePool, ListQuota, QuotaStore, ReadAgentQuota, ReadPool,
    ReportObservation, SetPoolMembers, UpdateAlertRule, UpdateBudget, UpdatePool, WindowInput,
};
use aw_application::task::TaskFailure;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
    routing::{get, put},
};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    health,
    task::{self, into_response, mutation_preface, parse_revision, read_preface},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route(
            "/v1/workspaces/{workspace_id}/quota/pools",
            get(list_pools).post(create_pool),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/pools/{pool_id}",
            get(get_pool).patch(update_pool),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/pools/{pool_id}/members",
            put(set_members),
        )
        .route(
            "/v1/workspaces/{workspace_id}/agents/{agent_id}/quota",
            get(get_agent_quota),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/pools/{pool_id}/observations",
            get(list_observations).post(report_observation),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/budgets",
            get(list_budgets).post(create_budget),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/budgets/{budget_id}",
            put(update_budget),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/alert-rules",
            get(list_rules).post(create_rule),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/alert-rules/{rule_id}",
            put(update_rule),
        )
        .route(
            "/v1/workspaces/{workspace_id}/quota/alerts",
            get(list_alerts),
        )
}

async fn list_pools(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let query = match list_query(uri.query(), QueryMode::Pools) {
        Ok(query) => query,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .list_pools(list_command(proof, workspace_id, None, query))
            .await,
    )
}

async fn create_pool(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match create_pool_command(workspace_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.quota.create_pool(command).await)
}

async fn get_pool(
    State(state): State<health::HubState>,
    Path((workspace_id, pool_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .quota
            .get_pool(ReadPool {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                pool_id: *pool_id.as_bytes(),
            })
            .await,
    )
}

async fn update_pool(
    State(state): State<health::HubState>,
    Path((workspace_id, pool_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected = match required_revision(&body) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    if !only_keys(&body, &["expected_revision", "visibility", "name"]) {
        return task::task_fail(&request_id, TaskFailure::InvalidRequest);
    }
    let visibility = match required_string(&body, "visibility") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let name = match optional_string(&body, "name") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .update_pool(UpdatePool {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                pool_id: *pool_id.as_bytes(),
                expected_revision: expected,
                visibility,
                name,
            })
            .await,
    )
}

async fn set_members(
    State(state): State<health::HubState>,
    Path((workspace_id, pool_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !only_keys(&body, &["expected_revision", "agent_ids", "reason"]) {
        return task::task_fail(&request_id, TaskFailure::InvalidRequest);
    }
    let expected = match required_revision(&body) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let reason = match required_string(&body, "reason") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let agent_ids = match uuid_list(&body, "agent_ids") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .set_members(SetPoolMembers {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                pool_id: *pool_id.as_bytes(),
                expected_revision: expected,
                agent_ids,
                reason,
            })
            .await,
    )
}

async fn get_agent_quota(
    State(state): State<health::HubState>,
    Path((workspace_id, agent_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .quota
            .get_agent_quota(ReadAgentQuota {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                agent_id: *agent_id.as_bytes(),
            })
            .await,
    )
}

async fn list_observations(
    State(state): State<health::HubState>,
    Path((workspace_id, pool_id)): Path<(Uuid, Uuid)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let query = match list_query(uri.query(), QueryMode::Timed) {
        Ok(query) => query,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .list_observations(list_command(proof, workspace_id, Some(pool_id), query))
            .await,
    )
}

async fn report_observation(
    State(state): State<health::HubState>,
    Path((workspace_id, pool_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match report_command(workspace_id, pool_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.quota.report_observation(command).await)
}

async fn list_budgets(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let query = match list_query(uri.query(), QueryMode::Budgets) {
        Ok(query) => query,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .list_budgets(list_command(proof, workspace_id, None, query))
            .await,
    )
}

async fn create_budget(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match budget_create(workspace_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.quota.create_budget(command).await)
}

async fn update_budget(
    State(state): State<health::HubState>,
    Path((workspace_id, budget_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match budget_update(workspace_id, budget_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.quota.update_budget(command).await)
}

async fn list_rules(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let query = match list_query(uri.query(), QueryMode::Plain) {
        Ok(query) => query,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .list_alert_rules(list_command(proof, workspace_id, None, query))
            .await,
    )
}

async fn create_rule(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !only_keys(&body, &["pool_id", "threshold", "metric", "enabled"]) {
        return task::task_fail(&request_id, TaskFailure::InvalidRequest);
    }
    let pool_id = match required_uuid(&body, "pool_id") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let metric = match required_string(&body, "metric") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let threshold = match required_string(&body, "threshold") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let enabled = match required_bool(&body, "enabled") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .create_alert_rule(CreateAlertRule {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                pool_id: *pool_id.as_bytes(),
                threshold,
                metric,
                enabled,
            })
            .await,
    )
}

async fn update_rule(
    State(state): State<health::HubState>,
    Path((workspace_id, rule_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !only_keys(
        &body,
        &[
            "pool_id",
            "threshold",
            "metric",
            "enabled",
            "expected_revision",
        ],
    ) {
        return task::task_fail(&request_id, TaskFailure::InvalidRequest);
    }
    let expected = match required_revision(&body) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let pool_id = match required_uuid(&body, "pool_id") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let metric = match required_string(&body, "metric") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let threshold = match required_string(&body, "threshold") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let enabled = match required_bool(&body, "enabled") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .update_alert_rule(UpdateAlertRule {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                rule_id: *rule_id.as_bytes(),
                expected_revision: expected,
                pool_id: *pool_id.as_bytes(),
                threshold,
                metric,
                enabled,
            })
            .await,
    )
}

async fn list_alerts(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let query = match list_query(uri.query(), QueryMode::Timed) {
        Ok(query) => query,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .quota
            .list_alerts(list_command(proof, workspace_id, None, query))
            .await,
    )
}

struct ParsedList {
    limit: i64,
    cursor: Option<String>,
    agent_id: Option<Uuid>,
    project_id: Option<Uuid>,
    before: Option<String>,
    after: Option<String>,
    oldest: bool,
}

enum QueryMode {
    Pools,
    Budgets,
    Timed,
    Plain,
}

fn list_command(
    proof: aw_application::task::Proof,
    workspace_id: Uuid,
    pool_id: Option<Uuid>,
    query: ParsedList,
) -> ListQuota {
    ListQuota {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        limit: query.limit,
        cursor: query.cursor,
        agent_id: query.agent_id.map(|id| *id.as_bytes()),
        project_id: query.project_id.map(|id| *id.as_bytes()),
        pool_id: pool_id.map(|id| *id.as_bytes()),
        before: query.before,
        after: query.after,
        oldest: query.oldest,
    }
}

fn list_query(raw: Option<&str>, mode: QueryMode) -> Result<ParsedList, TaskFailure> {
    let mut limit = 50;
    let mut cursor = None;
    let mut agent_id = None;
    let mut project_id = None;
    let mut before = None;
    let mut after = None;
    let mut oldest = false;
    let mut saw_limit = false;
    let mut saw_sort = false;
    for pair in raw.unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or(TaskFailure::InvalidRequest)?;
        match key {
            "limit" if !saw_limit => {
                saw_limit = true;
                limit = value.parse().map_err(|_| TaskFailure::InvalidRequest)?;
            }
            "page_cursor" if cursor.is_none() => cursor = Some(value.to_owned()),
            "agent_id" if agent_id.is_none() && matches!(mode, QueryMode::Pools) => {
                agent_id = Some(parse_uuid(value)?);
            }
            "project_id" if project_id.is_none() && matches!(mode, QueryMode::Budgets) => {
                project_id = Some(parse_uuid(value)?);
            }
            "before" if before.is_none() && matches!(mode, QueryMode::Timed) => {
                before = Some(value.to_owned());
            }
            "after" if after.is_none() && matches!(mode, QueryMode::Timed) => {
                after = Some(value.to_owned());
            }
            "sort" if !saw_sort && matches!(mode, QueryMode::Timed) => {
                saw_sort = true;
                oldest = match value {
                    "default" => false,
                    "oldest" => true,
                    _ => return Err(TaskFailure::InvalidRequest),
                };
            }
            _ => return Err(TaskFailure::InvalidRequest),
        }
    }
    Ok(ParsedList {
        limit,
        cursor,
        agent_id,
        project_id,
        before,
        after,
        oldest,
    })
}

fn create_pool_command(
    workspace_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<CreatePool, TaskFailure> {
    if !only_keys(
        body,
        &[
            "name",
            "provider",
            "safe_provider_reference",
            "metric",
            "unit",
            "window",
            "visibility",
            "model",
        ],
    ) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(CreatePool {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        name: required_string(body, "name")?,
        provider: required_string(body, "provider")?,
        safe_provider_reference: required_string(body, "safe_provider_reference")?,
        metric: required_string(body, "metric")?,
        unit: required_string(body, "unit")?,
        window: required_window(body)?,
        visibility: required_string(body, "visibility")?,
        model: optional_string(body, "model")?,
    })
}

pub(crate) fn report_command(
    workspace_id: Uuid,
    pool_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<ReportObservation, TaskFailure> {
    if !only_keys(
        body,
        &[
            "pool_id",
            "metric",
            "unit",
            "window",
            "observed_at",
            "source_kind",
            "source_ref",
            "confidence",
            "used",
            "limit",
            "remaining",
            "utilization",
            "availability",
            "rate_limited",
            "attributable_increment",
            "model",
            "overage_basis",
            "source_observation_id",
        ],
    ) {
        return Err(TaskFailure::InvalidRequest);
    }
    let body_pool = required_uuid(body, "pool_id")?;
    if body_pool != pool_id {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(ReportObservation {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        pool_id: *pool_id.as_bytes(),
        metric: required_string(body, "metric")?,
        unit: required_string(body, "unit")?,
        window: required_window(body)?,
        observed_at: nullable_string(body, "observed_at")?,
        source_kind: required_string(body, "source_kind")?,
        source_ref: required_string(body, "source_ref")?,
        confidence: required_string(body, "confidence")?,
        used: nullable_string(body, "used")?,
        limit: nullable_string(body, "limit")?,
        remaining: nullable_string(body, "remaining")?,
        utilization: nullable_string(body, "utilization")?,
        availability: required_string(body, "availability")?,
        rate_limited: required_bool(body, "rate_limited")?,
        attributable_increment: optional_string(body, "attributable_increment")?,
        model: optional_nullable_string(body, "model")?,
        overage_basis: optional_string(body, "overage_basis")?,
        source_observation_id: optional_string(body, "source_observation_id")?,
    })
}

fn budget_create(
    workspace_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<CreateBudget, TaskFailure> {
    if !only_keys(
        body,
        &[
            "name",
            "metric",
            "unit",
            "window",
            "limit",
            "project_id",
            "pool_id",
        ],
    ) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(CreateBudget {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        name: required_string(body, "name")?,
        metric: required_string(body, "metric")?,
        unit: required_string(body, "unit")?,
        window: required_window(body)?,
        limit: required_string(body, "limit")?,
        project_id: optional_uuid(body, "project_id")?.map(|id| *id.as_bytes()),
        pool_id: optional_uuid(body, "pool_id")?.map(|id| *id.as_bytes()),
    })
}

fn budget_update(
    workspace_id: Uuid,
    budget_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<UpdateBudget, TaskFailure> {
    if !only_keys(
        body,
        &[
            "name",
            "metric",
            "unit",
            "window",
            "limit",
            "expected_revision",
            "project_id",
            "pool_id",
        ],
    ) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(UpdateBudget {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        budget_id: *budget_id.as_bytes(),
        expected_revision: required_revision(body)?,
        name: required_string(body, "name")?,
        metric: required_string(body, "metric")?,
        unit: required_string(body, "unit")?,
        window: required_window(body)?,
        limit: required_string(body, "limit")?,
        project_id: optional_uuid(body, "project_id")?.map(|id| *id.as_bytes()),
        pool_id: optional_uuid(body, "pool_id")?.map(|id| *id.as_bytes()),
    })
}

fn required_window(body: &Value) -> Result<WindowInput, TaskFailure> {
    let Some(window) = body.get("window") else {
        return Err(TaskFailure::InvalidRequest);
    };
    if !only_keys(
        window,
        &["kind", "semantics", "duration_seconds", "reset_at"],
    ) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(WindowInput {
        kind: required_string(window, "kind")?,
        semantics: required_string(window, "semantics")?,
        duration_seconds: nullable_i64(window, "duration_seconds")?,
        reset_at: nullable_string(window, "reset_at")?,
    })
}

fn only_keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
}

fn required_string(value: &Value, key: &str) -> Result<String, TaskFailure> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(TaskFailure::InvalidRequest)
}

fn optional_string(value: &Value, key: &str) -> Result<Option<String>, TaskFailure> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn nullable_string(value: &Value, key: &str) -> Result<Option<String>, TaskFailure> {
    match value.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn optional_nullable_string(value: &Value, key: &str) -> Result<Option<String>, TaskFailure> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn nullable_i64(value: &Value, key: &str) -> Result<Option<i64>, TaskFailure> {
    match value.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_i64().map(Some).ok_or(TaskFailure::InvalidRequest),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn required_bool(value: &Value, key: &str) -> Result<bool, TaskFailure> {
    value
        .get(key)
        .and_then(Value::as_bool)
        .ok_or(TaskFailure::InvalidRequest)
}

fn required_revision(value: &Value) -> Result<i64, TaskFailure> {
    parse_revision(
        value
            .get("expected_revision")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
}

fn required_uuid(value: &Value, key: &str) -> Result<Uuid, TaskFailure> {
    parse_uuid(value.get(key).and_then(Value::as_str).unwrap_or(""))
}

fn optional_uuid(value: &Value, key: &str) -> Result<Option<Uuid>, TaskFailure> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(parse_uuid(text)?)),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn uuid_list(value: &Value, key: &str) -> Result<Vec<[u8; 16]>, TaskFailure> {
    let Some(items) = value.get(key).and_then(Value::as_array) else {
        return Err(TaskFailure::InvalidRequest);
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .ok_or(TaskFailure::InvalidRequest)
                .and_then(parse_uuid)
                .map(|id| *id.as_bytes())
        })
        .collect()
}

fn parse_uuid(value: &str) -> Result<Uuid, TaskFailure> {
    let id = Uuid::parse_str(value).map_err(|_| TaskFailure::InvalidRequest)?;
    if value != id.to_string() {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aw_application::task::{Proof, ProofClass};

    #[test]
    fn shared_fixture_observation_parses() {
        let pool = Uuid::nil();
        let body = serde_json::json!({
            "pool_id": pool.to_string(),
            "metric": "tokens",
            "unit": "tokens",
            "window": {
                "kind": "five_hour",
                "semantics": "rolling",
                "duration_seconds": 18000,
                "reset_at": null
            },
            "observed_at": "2026-12-01T16:15:00.000000Z",
            "source_kind": "official_api",
            "source_ref": "aw.fixture.quota.nonproduction",
            "confidence": "reported",
            "used": null,
            "limit": "100",
            "remaining": "40",
            "utilization": "60",
            "availability": "available",
            "rate_limited": false,
            "source_observation_id": "shared-1",
            "attributable_increment": "1"
        });
        let parsed = report_command(
            pool,
            pool,
            Proof {
                class: ProofClass::WebSession,
                hex: "ab".repeat(32),
                request_id: None,
            },
            [0; 16],
            &body,
        );
        assert!(parsed.is_ok());
    }
}
