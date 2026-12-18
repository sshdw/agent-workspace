//! Git link and external-operation routes. Permissions are checked in the store.

use aw_application::git::{
    EvidenceRef, GitStore, ListGitLinks, MarkExternalSubmitted, ReadExternal, ReadGitLink,
    ReconcileExternal, RecordExternalIntent, ReportGitLink, VerifyGitLink,
};
use aw_application::task::TaskFailure;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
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
            "/v1/workspaces/{workspace_id}/git/links",
            get(list_links).post(report_link),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/links/{git_link_id}",
            get(get_link),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/links/{git_link_id}/verify",
            post(verify_link),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/operations",
            get(task::list_external_operations).post(record_intent),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/operations/{external_operation_id}",
            get(get_operation),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/operations/{external_operation_id}/submit",
            post(mark_submitted),
        )
        .route(
            "/v1/workspaces/{workspace_id}/git/operations/{external_operation_id}/reconcile",
            post(reconcile),
        )
}

fn object(value: &Value) -> Result<&serde_json::Map<String, Value>, TaskFailure> {
    value.as_object().ok_or(TaskFailure::InvalidRequest)
}

fn required_string(body: &Value, key: &str) -> Result<String, TaskFailure> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(TaskFailure::InvalidRequest)
}

fn optional_string(body: &Value, key: &str) -> Result<Option<String>, TaskFailure> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn optional_uuid(body: &Value, key: &str) -> Result<Option<Uuid>, TaskFailure> {
    match optional_string(body, key)? {
        None => Ok(None),
        Some(value) => {
            let id = Uuid::parse_str(&value).map_err(|_| TaskFailure::InvalidRequest)?;
            if value != id.to_string() {
                return Err(TaskFailure::InvalidRequest);
            }
            Ok(Some(id))
        }
    }
}

fn required_uuid(body: &Value, key: &str) -> Result<Uuid, TaskFailure> {
    optional_uuid(body, key)?.ok_or(TaskFailure::InvalidRequest)
}

fn evidence_list(body: &Value) -> Result<Vec<EvidenceRef>, TaskFailure> {
    let Some(items) = body.get("evidence") else {
        return Ok(Vec::new());
    };
    let items = items.as_array().ok_or(TaskFailure::InvalidRequest)?;
    if items.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut refs = Vec::new();
    for item in items {
        let map = object(item)?;
        if map.len() < 2
            || map
                .keys()
                .any(|key| key != "kind" && key != "id" && key != "project_id" && key != "revision")
        {
            return Err(TaskFailure::InvalidRequest);
        }
        refs.push(EvidenceRef {
            kind: required_string(item, "kind")?,
            id: *required_uuid(item, "id")?.as_bytes(),
        });
    }
    Ok(refs)
}

async fn list_links(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match page_limit(uri.query()) {
        Ok(limit) => limit,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let project_id = match query_uuid(uri.query(), "project_id") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let task_id = match query_uuid(uri.query(), "task_id") {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .git
            .list_links(ListGitLinks {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                project_id: project_id.map(|id| *id.as_bytes()),
                task_id: task_id.map(|id| *id.as_bytes()),
                limit,
            })
            .await,
    )
}

fn page_limit(query: Option<&str>) -> Result<i64, TaskFailure> {
    let Some(query) = query else {
        return Ok(50);
    };
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key == "page_size" {
            let parsed: i64 = value.parse().map_err(|_| TaskFailure::InvalidRequest)?;
            if !(1..=100).contains(&parsed) {
                return Err(TaskFailure::InvalidRequest);
            }
            return Ok(parsed);
        }
        if key == "cursor" && !value.is_empty() {
            return Err(TaskFailure::Cursor);
        }
    }
    Ok(50)
}

fn query_uuid(query: Option<&str>, name: &str) -> Result<Option<Uuid>, TaskFailure> {
    let Some(query) = query else {
        return Ok(None);
    };
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key == name {
            let id = Uuid::parse_str(value).map_err(|_| TaskFailure::InvalidRequest)?;
            if value != id.to_string() {
                return Err(TaskFailure::InvalidRequest);
            }
            return Ok(Some(id));
        }
    }
    Ok(None)
}

async fn report_link(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match report_command(workspace_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.git.report_link(command).await)
}

fn report_command(
    workspace_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<ReportGitLink, TaskFailure> {
    let map = object(body)?;
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "kind"
                | "repository_id"
                | "summary"
                | "url"
                | "commit"
                | "branch"
                | "worktree"
                | "task_id"
                | "related"
        ) {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    let worktree = body.get("worktree");
    let (
        worktree_id,
        worktree_repository_id,
        worktree_branch,
        worktree_commit,
        dirty_paths,
        evidence_id,
    ) = if let Some(worktree) = worktree {
        let map = object(worktree)?;
        for key in map.keys() {
            if !matches!(
                key.as_str(),
                "repository_id"
                    | "worktree_id"
                    | "branch"
                    | "commit"
                    | "dirty_paths"
                    | "evidence_id"
            ) {
                return Err(TaskFailure::InvalidRequest);
            }
        }
        let dirty = match worktree.get("dirty_paths") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or(TaskFailure::InvalidRequest)
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(TaskFailure::InvalidRequest),
        };
        (
            optional_uuid(worktree, "worktree_id")?,
            Some(required_uuid(worktree, "repository_id")?),
            optional_string(worktree, "branch")?,
            optional_string(worktree, "commit")?,
            dirty,
            optional_uuid(worktree, "evidence_id")?,
        )
    } else {
        (None, None, None, None, Vec::new(), None)
    };
    Ok(ReportGitLink {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        kind: required_string(body, "kind")?,
        repository_id: *required_uuid(body, "repository_id")?.as_bytes(),
        summary: required_string(body, "summary")?,
        url: optional_string(body, "url")?,
        commit: optional_string(body, "commit")?,
        branch: optional_string(body, "branch")?,
        task_id: optional_uuid(body, "task_id")?.map(|id| *id.as_bytes()),
        worktree_id: worktree_id.map(|id| *id.as_bytes()),
        worktree_repository_id: worktree_repository_id.map(|id| *id.as_bytes()),
        worktree_branch,
        worktree_commit,
        dirty_paths,
        evidence_id: evidence_id.map(|id| *id.as_bytes()),
    })
}

async fn get_link(
    State(state): State<health::HubState>,
    Path((workspace_id, git_link_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .git
            .get_link(ReadGitLink {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                git_link_id: *git_link_id.as_bytes(),
            })
            .await,
    )
}

async fn verify_link(
    State(state): State<health::HubState>,
    Path((workspace_id, git_link_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match verify_command(workspace_id, git_link_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.git.verify_link(command).await)
}

fn verify_command(
    workspace_id: Uuid,
    git_link_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<VerifyGitLink, TaskFailure> {
    let map = object(body)?;
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "expected_revision" | "outcome" | "reason" | "evidence"
        ) {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    Ok(VerifyGitLink {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        git_link_id: *git_link_id.as_bytes(),
        expected_revision: parse_revision(&required_string(body, "expected_revision")?)?,
        outcome: required_string(body, "outcome")?,
        reason: required_string(body, "reason")?,
        evidence: evidence_list(body)?,
    })
}

async fn record_intent(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let map = match object(&body) {
        Ok(map) => map,
        Err(error) => return task::task_fail(&request_id, error),
    };
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "action"
                | "repository_id"
                | "reason"
                | "task_id"
                | "ownership"
                | "expected_revision"
                | "target_ref"
                | "confirmation_id"
                | "checkpoint_id"
                | "related"
        ) {
            return task::task_fail(&request_id, TaskFailure::InvalidRequest);
        }
    }
    let command = match (|| {
        Ok(RecordExternalIntent {
            proof,
            workspace_id: *workspace_id.as_bytes(),
            operation_id,
            action: required_string(&body, "action")?,
            repository_id: *required_uuid(&body, "repository_id")?.as_bytes(),
            reason: required_string(&body, "reason")?,
            task_id: optional_uuid(&body, "task_id")?.map(|id| *id.as_bytes()),
            target_ref: optional_string(&body, "target_ref")?,
            confirmation_id: optional_uuid(&body, "confirmation_id")?.map(|id| *id.as_bytes()),
        })
    })() {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.git.record_intent(command).await)
}

async fn get_operation(
    State(state): State<health::HubState>,
    Path((workspace_id, external_operation_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .git
            .get_operation(ReadExternal {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                external_operation_id: *external_operation_id.as_bytes(),
            })
            .await,
    )
}

async fn mark_submitted(
    State(state): State<health::HubState>,
    Path((workspace_id, external_operation_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected = match required_string(&body, "expected_revision")
        .and_then(|value| parse_revision(&value))
    {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .git
            .mark_submitted(MarkExternalSubmitted {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                external_operation_id: *external_operation_id.as_bytes(),
                expected_revision: expected,
            })
            .await,
    )
}

async fn reconcile(
    State(state): State<health::HubState>,
    Path((workspace_id, external_operation_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match (|| {
        Ok(ReconcileExternal {
            proof,
            workspace_id: *workspace_id.as_bytes(),
            operation_id,
            external_operation_id: *external_operation_id.as_bytes(),
            expected_revision: parse_revision(&required_string(&body, "expected_revision")?)?,
            outcome: required_string(&body, "outcome")?,
            reason: required_string(&body, "reason")?,
            evidence: evidence_list(&body)?,
        })
    })() {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.git.reconcile(command).await)
}
