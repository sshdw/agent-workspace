//! Knowledge and workspace search routes.

use aw_application::knowledge::{
    CreateKnowledge, KnowledgeStore, KnowledgeText, KnowledgeTransition, ObjectRef, ReadKnowledge,
    ReviseKnowledge, SearchKnowledge, SupersedeKnowledge,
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
            "/v1/workspaces/{workspace_id}/knowledge",
            post(create_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}",
            get(get_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/versions",
            post(revise_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/versions/{knowledge_version_id}",
            get(get_version),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/submit",
            post(promote_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/promote",
            post(promote_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/approve",
            post(approve_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/reject",
            post(reject_knowledge),
        )
        .route(
            "/v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/supersede",
            post(supersede_knowledge),
        )
        .route("/v1/workspaces/{workspace_id}/search", get(search))
}

struct SearchQuery {
    q: String,
    kind: Option<String>,
    project_id: Option<Uuid>,
}

fn search_query(raw: Option<&str>) -> Result<SearchQuery, TaskFailure> {
    let mut query = None;
    let mut kind = None;
    let mut project_id = None;
    for pair in raw.unwrap_or("").split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or(TaskFailure::InvalidRequest)?;
        let value = percent_decode(value)?;
        match key {
            "q" if query.is_none() => query = Some(value),
            "kind" if kind.is_none() => kind = Some(value),
            "project_id" if project_id.is_none() => {
                let id = Uuid::parse_str(&value).map_err(|_| TaskFailure::InvalidRequest)?;
                if value != id.to_string() {
                    return Err(TaskFailure::InvalidRequest);
                }
                project_id = Some(id);
            }
            _ => return Err(TaskFailure::InvalidRequest),
        }
    }
    Ok(SearchQuery {
        q: query.ok_or(TaskFailure::InvalidRequest)?,
        kind,
        project_id,
    })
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

async fn search(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let query = match search_query(uri.query()) {
        Ok(query) => query,
        Err(error) => {
            let request_id = health::request_id(&state);
            return task::task_fail(&request_id, error);
        }
    };
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .knowledge
            .search(SearchKnowledge {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                query: query.q,
                kind: query.kind,
                project_id: query.project_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn create_knowledge(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match create_command(workspace_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.knowledge.create_knowledge(command).await)
}

async fn revise_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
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
    let text = match optional_text(&body) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let artifact = match optional_uuid(
        body.get("artifact")
            .and_then(|item| item.get("artifact_version_id")),
    ) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .knowledge
            .revise_knowledge(ReviseKnowledge {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                knowledge_id: *knowledge_id.as_bytes(),
                expected_revision: expected,
                text,
                artifact_version_id: artifact.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn promote_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    transition(
        &state,
        workspace_id,
        knowledge_id,
        headers,
        body,
        Transition::Promote,
    )
    .await
}

async fn approve_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    transition(
        &state,
        workspace_id,
        knowledge_id,
        headers,
        body,
        Transition::Approve,
    )
    .await
}

async fn reject_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    transition(
        &state,
        workspace_id,
        knowledge_id,
        headers,
        body,
        Transition::Reject,
    )
    .await
}

async fn supersede_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match supersede_command(workspace_id, knowledge_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state.knowledge.supersede_knowledge(command).await,
    )
}

async fn get_knowledge(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    read(&state, workspace_id, knowledge_id, None, headers).await
}

async fn get_version(
    State(state): State<health::HubState>,
    Path((workspace_id, knowledge_id, version_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    read(
        &state,
        workspace_id,
        knowledge_id,
        Some(version_id),
        headers,
    )
    .await
}

async fn read(
    state: &health::HubState,
    workspace_id: Uuid,
    knowledge_id: Uuid,
    version_id: Option<Uuid>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .knowledge
            .read_knowledge(ReadKnowledge {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                knowledge_id: *knowledge_id.as_bytes(),
                knowledge_version_id: version_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

enum Transition {
    Promote,
    Approve,
    Reject,
}

async fn transition(
    state: &health::HubState,
    workspace_id: Uuid,
    knowledge_id: Uuid,
    headers: HeaderMap,
    body: Value,
    kind: Transition,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match action_command(workspace_id, knowledge_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let result = match kind {
        Transition::Promote => state.knowledge.promote_knowledge(command).await,
        Transition::Approve => state.knowledge.approve_knowledge(command).await,
        Transition::Reject => state.knowledge.reject_knowledge(command).await,
    };
    into_response(&request_id, result)
}

fn create_command(
    workspace_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<CreateKnowledge, TaskFailure> {
    let object = body.as_object().ok_or(TaskFailure::InvalidRequest)?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "kind"
                | "title"
                | "reason"
                | "project_id"
                | "body"
                | "artifact"
                | "related"
                | "sources"
                | "constraints"
                | "affected_resources"
                | "approvals_required"
                | "evidence"
        ) {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    let text = required_text(body)?;
    let kind = body
        .get("kind")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    let project_id = optional_uuid(body.get("project_id"))?;
    let artifact_version_id = match body.get("artifact") {
        None => None,
        Some(value) => {
            let artifact = value.as_object().ok_or(TaskFailure::InvalidRequest)?;
            if artifact.len() != 2
                || !artifact.contains_key("artifact_id")
                || !artifact.contains_key("artifact_version_id")
            {
                return Err(TaskFailure::InvalidRequest);
            }
            Some(*required_uuid(artifact.get("artifact_version_id"))?.as_bytes())
        }
    };
    Ok(CreateKnowledge {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        project_id: project_id.map(|id| *id.as_bytes()),
        kind: kind.to_owned(),
        text,
        artifact_version_id,
        related: related(body)?,
    })
}

fn supersede_command(
    workspace_id: Uuid,
    knowledge_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<SupersedeKnowledge, TaskFailure> {
    Ok(SupersedeKnowledge {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        knowledge_id: *knowledge_id.as_bytes(),
        knowledge_version_id: *required_uuid(body.get("knowledge_version_id"))?.as_bytes(),
        expected_revision: required_revision(body)?,
        replacement_knowledge_id: *required_uuid(body.get("replacement_knowledge_id"))?.as_bytes(),
        replacement_version_id: *required_uuid(body.get("replacement_version_id"))?.as_bytes(),
        expected_replacement_revision: parse_revision(
            body.get("expected_replacement_revision")
                .and_then(Value::as_str)
                .ok_or(TaskFailure::InvalidRequest)?,
        )?,
        reason: required_string(body, "reason")?,
    })
}

fn action_command(
    workspace_id: Uuid,
    knowledge_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<KnowledgeTransition, TaskFailure> {
    Ok(KnowledgeTransition {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        knowledge_id: *knowledge_id.as_bytes(),
        knowledge_version_id: *required_uuid(body.get("knowledge_version_id"))?.as_bytes(),
        expected_revision: required_revision(body)?,
        reason: required_string(body, "reason")?,
    })
}

fn required_text(body: &Value) -> Result<KnowledgeText, TaskFailure> {
    Ok(KnowledgeText {
        title: required_string(body, "title")?,
        reason: required_string(body, "reason")?,
        body: optional_string(body, "body")?,
        sources: string_list(body.get("sources"))?,
    })
}

fn optional_text(body: &Value) -> Result<Option<KnowledgeText>, TaskFailure> {
    if body.get("title").is_none() && body.get("body").is_none() && body.get("reason").is_none() {
        return Ok(None);
    }
    Ok(Some(KnowledgeText {
        title: required_string(body, "title")?,
        reason: required_string(body, "reason")?,
        body: optional_string(body, "body")?,
        sources: string_list(body.get("sources"))?,
    }))
}

fn related(body: &Value) -> Result<Vec<ObjectRef>, TaskFailure> {
    let Some(value) = body.get("related") else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or(TaskFailure::InvalidRequest)?;
    items
        .iter()
        .map(|item| {
            Ok(ObjectRef {
                kind: item
                    .get("kind")
                    .and_then(Value::as_str)
                    .ok_or(TaskFailure::InvalidRequest)?
                    .to_owned(),
                id: *required_uuid(item.get("id"))?.as_bytes(),
            })
        })
        .collect()
}

fn required_revision(body: &Value) -> Result<i64, TaskFailure> {
    parse_revision(
        body.get("expected_revision")
            .and_then(Value::as_str)
            .ok_or(TaskFailure::InvalidRequest)?,
    )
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
        Some(value) => value
            .as_str()
            .map(|text| Some(text.to_owned()))
            .ok_or(TaskFailure::InvalidRequest),
    }
}

fn string_list(value: Option<&Value>) -> Result<Vec<String>, TaskFailure> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or(TaskFailure::InvalidRequest)?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or(TaskFailure::InvalidRequest)
        })
        .collect()
}

fn optional_uuid(value: Option<&Value>) -> Result<Option<Uuid>, TaskFailure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(required_uuid(Some(value))?)),
    }
}

fn required_uuid(value: Option<&Value>) -> Result<Uuid, TaskFailure> {
    let text = value
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    let id = Uuid::parse_str(text).map_err(|_| TaskFailure::InvalidRequest)?;
    if text != id.to_string() {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(id)
}
