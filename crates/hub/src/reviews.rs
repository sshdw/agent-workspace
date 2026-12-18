//! Review routes. The body does not choose the reviewer kind.

use aw_application::review::{RequestReview, ReviewEvidence, ReviewStore, SubmitReview};
use aw_application::task::TaskFailure;
use aw_domain::ownership::Ownership;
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
    task::{self, into_response, mutation_preface, parse_revision},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews",
            get(task::list_reviews).post(request_review),
        )
        .route(
            "/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews/{review_id}/submit",
            post(submit_review),
        )
}

fn required_string(body: &Value, key: &str) -> Result<String, TaskFailure> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(TaskFailure::InvalidRequest)
}

fn required_uuid(body: &Value, key: &str) -> Result<Uuid, TaskFailure> {
    let value = required_string(body, key)?;
    let id = Uuid::parse_str(&value).map_err(|_| TaskFailure::InvalidRequest)?;
    if value != id.to_string() {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(id)
}

fn ownership(body: &Value) -> Result<Option<Ownership>, TaskFailure> {
    let Some(value) = body.get("ownership") else {
        return Ok(None);
    };
    let attempt = required_uuid(value, "attempt_id")?;
    let lease = required_uuid(value, "lease_id")?;
    let generation = parse_revision(&required_string(value, "generation")?)?;
    Ownership::new(*attempt.as_bytes(), *lease.as_bytes(), generation)
        .ok_or(TaskFailure::InvalidRequest)
        .map(Some)
}

async fn request_review(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let criteria = match body.get("criteria_ids") {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or(TaskFailure::InvalidRequest)
            })
            .collect::<Result<Vec<_>, _>>(),
        _ => Err(TaskFailure::InvalidRequest),
    };
    let criteria = match criteria {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let command = match (|| {
        Ok(RequestReview {
            proof,
            workspace_id: *workspace_id.as_bytes(),
            operation_id,
            task_id: *task_id.as_bytes(),
            expected_revision: parse_revision(&required_string(&body, "expected_revision")?)?,
            result_id: *required_uuid(&body, "result_id")?.as_bytes(),
            context_version: required_string(&body, "context_version")?,
            ownership: ownership(&body)?,
            criteria_ids: criteria,
        })
    })() {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.reviews.request_review(command).await)
}

async fn submit_review(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, review_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let evidence = match evidence_of(&body) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let command = match (|| {
        Ok(SubmitReview {
            proof,
            workspace_id: *workspace_id.as_bytes(),
            operation_id,
            task_id: *task_id.as_bytes(),
            review_id: *review_id.as_bytes(),
            expected_revision: parse_revision(&required_string(&body, "expected_revision")?)?,
            expected_task_revision: parse_revision(&required_string(
                &body,
                "expected_task_revision",
            )?)?,
            result_id: *required_uuid(&body, "result_id")?.as_bytes(),
            verdict: required_string(&body, "verdict")?,
            findings: required_string(&body, "findings")?,
            evidence,
        })
    })() {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.reviews.submit_review(command).await)
}

fn evidence_of(body: &Value) -> Result<Vec<ReviewEvidence>, TaskFailure> {
    let Some(items) = body.get("evidence") else {
        return Ok(Vec::new());
    };
    let items = items.as_array().ok_or(TaskFailure::InvalidRequest)?;
    let mut evidence = Vec::new();
    for item in items {
        let link = match item.get("link") {
            None | Some(Value::Null) => None,
            Some(link) => Some(aw_application::git::EvidenceRef {
                kind: required_string(link, "kind")?,
                id: *required_uuid(link, "id")?.as_bytes(),
            }),
        };
        evidence.push(ReviewEvidence {
            check_id: required_string(item, "check_id")?,
            status: required_string(item, "status")?,
            link,
        });
    }
    Ok(evidence)
}
