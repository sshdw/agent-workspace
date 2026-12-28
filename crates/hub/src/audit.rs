//! Timeline, audit, and audit export. The three reads share filters and pagination.

use std::collections::BTreeMap;

use aw_application::audit::{ActivityKind, ActivityRead};
use aw_application::task::TaskFailure;
use axum::{
    Router,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
    routing::get,
};
use uuid::Uuid;

use crate::{
    health::{self, VERSION, VERSION_HEADER, with_headers},
    task::{self, cursor_key, page_limit, page_uuid, percent_decode},
};

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route("/v1/workspaces/{workspace_id}/timeline", get(list_timeline))
        .route(
            "/v1/workspaces/{workspace_id}/audit/export",
            get(export_audit),
        )
        .route("/v1/workspaces/{workspace_id}/audit", get(list_audit))
}

async fn list_timeline(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    read(&state, path, &uri, &headers, ActivityKind::Timeline).await
}

async fn list_audit(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    read(&state, path, &uri, &headers, ActivityKind::Audit).await
}

async fn export_audit(
    State(state): State<health::HubState>,
    path: Result<Path<String>, PathRejection>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    read(&state, path, &uri, &headers, ActivityKind::Export).await
}

async fn read(
    state: &health::HubState,
    path: Result<Path<String>, PathRejection>,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    kind: ActivityKind,
) -> Response {
    let workspace_id = match path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path(id)| page_uuid(&id))
    {
        Ok(id) => id,
        Err(error) => return task::task_fail(&health::request_id(state), error),
    };
    if headers.contains_key(header::AUTHORIZATION)
        && headers.get_all(header::COOKIE).iter().any(|header| {
            header.to_str().map_or(true, |cookie| {
                cookie
                    .split(';')
                    .any(|part| part.trim().starts_with("__Host-aw_session="))
            })
        })
    {
        return task::task_fail(&health::request_id(state), TaskFailure::InvalidCredential);
    }
    let (request_id, proof) =
        match task::read_preface_for_workspace(state, headers, Some(workspace_id)).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let command = match command(state, proof, uri, workspace_id, kind) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let (body, disclosure) = match state.tasks.read_activity(command).await {
        Ok(page) => page,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let response = crate::disclosure::page_json(disclosure, body.into());
    let mut response = with_headers(response, &request_id);
    response
        .headers_mut()
        .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
    response
}

fn command(
    state: &health::HubState,
    proof: aw_application::task::Proof,
    uri: &axum::http::Uri,
    workspace_id: Uuid,
    kind: ActivityKind,
) -> Result<ActivityRead, TaskFailure> {
    let invalid = TaskFailure::InvalidRequest;
    let mut params = BTreeMap::new();
    for pair in uri
        .query()
        .filter(|query| !query.is_empty())
        .into_iter()
        .flat_map(|query| query.split('&'))
    {
        let (name, value) = pair.split_once('=').ok_or(invalid)?;
        if value.is_empty() || params.insert(name, value).is_some() {
            return Err(invalid);
        }
    }
    let take = |params: &mut BTreeMap<&str, &str>, name| {
        params.remove(name).map(percent_decode).transpose()
    };
    let limit = match take(&mut params, "limit")? {
        None => page_limit(None)?,
        Some(value) => page_limit(Some(value.parse().map_err(|_| invalid)?))?,
    };
    let cursor = take(&mut params, "page_cursor")?;
    let project_id = take(&mut params, "project_id")?
        .map(|value| page_uuid(&value).map(|id| *id.as_bytes()))
        .transpose()?;
    let principal_id = take(&mut params, "principal_id")?
        .map(|value| page_uuid(&value).map(|id| *id.as_bytes()))
        .transpose()?;
    let entity_id = take(&mut params, "entity_id")?
        .map(|value| page_uuid(&value).map(|id| *id.as_bytes()))
        .transpose()?;
    let action = take(&mut params, "action")?;
    let before = take(&mut params, "before")?;
    let after = take(&mut params, "after")?;
    let oldest = match take(&mut params, "sort")?.as_deref() {
        None | Some("default") => false,
        Some("oldest") => true,
        Some(_) => return Err(invalid),
    };
    if !params.is_empty() {
        return Err(invalid);
    }
    Ok(ActivityRead {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        kind,
        limit,
        cursor,
        cursor_key: cursor_key(state)?,
        incarnation: *state
            .identity
            .incarnation()
            .ok_or(TaskFailure::Unavailable)?
            .as_bytes(),
        project_id,
        principal_id,
        entity_id,
        action,
        before,
        after,
        oldest,
    })
}
