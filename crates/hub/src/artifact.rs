//! Artifact version history, upload, publish, download, and tombstone routes.

use aw_application::artifact::{
    AbortUpload, ArchiveArtifact, ArchiveFolder, ArtifactStore, CreateFolder, CreateUpload,
    PublishUpload, ReadArtifact, StageBytes, TombstoneVersion, UpdateArtifact, UpdateFolder,
};
use aw_application::task::TaskFailure;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::{get, patch, post, put},
};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    health::{self, VERSION, VERSION_HEADER, with_headers},
    identity,
    task::{self, into_response, mutation_preface, parse_revision, read_preface},
};

const MAX_BLOB: usize = 64 * 1024 * 1024;

pub fn routes() -> Router<health::HubState> {
    Router::new()
        .route(
            "/v1/workspaces/{workspace_id}/artifact-uploads",
            post(create_upload),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}",
            get(task::get_artifact_upload),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}/content",
            put(stage_bytes),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}/publish",
            post(publish),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifact-uploads/{upload_id}/abort",
            post(abort_upload),
        )
        .route(
            "/v1/workspaces/{workspace_id}/folders",
            get(task::list_folders).post(create_folder),
        )
        .route(
            "/v1/workspaces/{workspace_id}/folders/{folder_id}",
            patch(update_folder),
        )
        .route(
            "/v1/workspaces/{workspace_id}/folders/{folder_id}/archive",
            post(archive_folder),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts",
            get(task::list_artifacts),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}",
            get(task::get_artifact).patch(update_artifact),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/archive",
            post(archive_artifact),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/versions",
            get(task::list_artifact_versions),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/versions/{artifact_version_id}",
            get(read_version),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/versions/{artifact_version_id}/content",
            get(download),
        )
        .route(
            "/v1/workspaces/{workspace_id}/artifacts/{artifact_id}/versions/{artifact_version_id}/tombstone",
            post(tombstone),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderBody {
    name: String,
    #[serde(default, deserialize_with = "present_id")]
    project_id: Option<Uuid>,
    #[serde(default, deserialize_with = "present_id")]
    parent_folder_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "present_name")]
    name: Option<String>,
    /// Null moves the folder to the root; leaving the field out keeps its parent.
    #[serde(default, deserialize_with = "present_folder")]
    parent_folder_id: Option<Option<Uuid>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactEditBody {
    #[serde(deserialize_with = "revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "present_name")]
    name: Option<String>,
    /// Null takes the artifact out of its folder; leaving the field out keeps it there.
    #[serde(default, deserialize_with = "present_folder")]
    folder_id: Option<Option<Uuid>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchiveBody {
    #[serde(deserialize_with = "revision")]
    pub(crate) expected_revision: i64,
    pub(crate) reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReasonBody {
    reason: String,
}

pub(crate) fn canonical_id<E: serde::de::Error>(text: &str) -> Result<Uuid, E> {
    Uuid::parse_str(text)
        .ok()
        .filter(|id| id.to_string() == text)
        .ok_or_else(|| E::custom("expected a canonical UUID"))
}

/// An optional ID may be left out, but not sent as null or in another spelling.
pub(crate) fn present_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Uuid>, D::Error> {
    canonical_id(&String::deserialize(deserializer)?).map(Some)
}

fn present_folder<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<Uuid>>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|text| canonical_id(&text))
        .transpose()
        .map(Some)
}

pub(crate) fn present_name<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

pub(crate) fn revision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_revision(&text)
        .ok()
        .filter(|value| value.to_string() == text)
        .ok_or_else(|| serde::de::Error::custom("expected a canonical revision"))
}

pub(crate) fn object_body<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, TaskFailure> {
    // Serde would also read the fields from a JSON array.
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(TaskFailure::InvalidRequest);
    }
    serde_json::from_slice(bytes).map_err(|_| TaskFailure::InvalidRequest)
}

async fn create_folder(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: FolderBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .create_folder(CreateFolder {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                name: body.name,
                project_id: body.project_id.map(|id| *id.as_bytes()),
                parent_folder_id: body.parent_folder_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

async fn update_folder(
    State(state): State<health::HubState>,
    Path((workspace_id, folder_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: FolderEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .update_folder(UpdateFolder {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                folder_id: *folder_id.as_bytes(),
                expected_revision: body.expected_revision,
                name: body.name,
                parent_folder_id: body
                    .parent_folder_id
                    .map(|parent| parent.map(|id| *id.as_bytes())),
            })
            .await,
    )
}

async fn archive_folder(
    State(state): State<health::HubState>,
    Path((workspace_id, folder_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: ArchiveBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .archive_folder(ArchiveFolder {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                folder_id: *folder_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn update_artifact(
    State(state): State<health::HubState>,
    Path((workspace_id, artifact_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: ArtifactEditBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .update_artifact(UpdateArtifact {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                artifact_id: *artifact_id.as_bytes(),
                expected_revision: body.expected_revision,
                name: body.name,
                folder_id: body.folder_id.map(|folder| folder.map(|id| *id.as_bytes())),
            })
            .await,
    )
}

async fn archive_artifact(
    State(state): State<health::HubState>,
    Path((workspace_id, artifact_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: ArchiveBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .archive_artifact(ArchiveArtifact {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                artifact_id: *artifact_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

async fn create_upload(
    State(state): State<health::HubState>,
    Path(workspace_id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let command = match upload_command(workspace_id, proof, operation_id, &body) {
        Ok(command) => command,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(&request_id, state.artifacts.create_upload(command).await)
}

async fn stage_bytes(
    State(state): State<health::HubState>,
    Path((workspace_id, upload_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !octet(&headers) {
        return identity::fail(
            &prepared.request_id,
            aw_application::identity::IdentityError::MediaType,
        );
    }
    if body.len() > MAX_BLOB {
        return task::task_fail(&prepared.request_id, TaskFailure::PayloadTooLarge);
    }
    let caller = match identity::authenticate(&state, &headers, true).await {
        Ok(caller) => caller,
        Err(error) => return identity::fail(&prepared.request_id, error),
    };
    let proof = match task::proof_of(&caller, &headers, &prepared.request_id) {
        Ok(proof) => proof,
        Err(error) => return task::task_fail(&prepared.request_id, error),
    };
    let operation_id = match task::operation_key(&headers) {
        Ok(id) => id,
        Err(error) => return task::task_fail(&prepared.request_id, error),
    };
    into_response(
        &prepared.request_id,
        state
            .artifacts
            .stage_bytes(StageBytes {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                upload_id: *upload_id.as_bytes(),
                bytes: body.to_vec(),
            })
            .await,
    )
}

async fn publish(
    State(state): State<health::HubState>,
    Path((workspace_id, upload_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected = match optional_revision(body.get("expected_artifact_revision")) {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .publish(PublishUpload {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                upload_id: *upload_id.as_bytes(),
                expected_artifact_revision: expected,
                ownership: None,
                expected_task_revision: None,
            })
            .await,
    )
}

async fn abort_upload(
    State(state): State<health::HubState>,
    Path((workspace_id, upload_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: ReasonBody = match object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task::task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .abort_upload(AbortUpload {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                upload_id: *upload_id.as_bytes(),
                reason: body.reason,
            })
            .await,
    )
}

async fn read_version(
    State(state): State<health::HubState>,
    Path((workspace_id, artifact_id, version_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    into_response(
        &request_id,
        state
            .artifacts
            .read_version(read_command(proof, workspace_id, artifact_id, version_id))
            .await,
    )
}

async fn download(
    State(state): State<health::HubState>,
    Path((workspace_id, artifact_id, version_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let (request_id, proof) = match read_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    match state
        .artifacts
        .download(read_command(proof, workspace_id, artifact_id, version_id))
        .await
    {
        Ok(download) => {
            let mut response = (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/octet-stream"),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"artifact.bin\""),
                    ),
                    (
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    ),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
                download.bytes,
            )
                .into_response();
            response = with_headers(response, &request_id);
            response
                .headers_mut()
                .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
            response
        }
        Err(error) => task::task_fail(&request_id, error),
    }
}

async fn tombstone(
    State(state): State<health::HubState>,
    Path((workspace_id, artifact_id, version_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let expected = match body
        .get("expected_revision")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)
        .and_then(parse_revision)
    {
        Ok(value) => value,
        Err(error) => return task::task_fail(&request_id, error),
    };
    let reason = match body.get("reason").and_then(Value::as_str) {
        Some(reason) => reason.to_owned(),
        None => return task::task_fail(&request_id, TaskFailure::InvalidRequest),
    };
    into_response(
        &request_id,
        state
            .artifacts
            .tombstone(TombstoneVersion {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                artifact_id: *artifact_id.as_bytes(),
                artifact_version_id: *version_id.as_bytes(),
                expected_revision: expected,
                reason,
            })
            .await,
    )
}

fn read_command(
    proof: aw_application::task::Proof,
    workspace_id: Uuid,
    artifact_id: Uuid,
    version_id: Uuid,
) -> ReadArtifact {
    ReadArtifact {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        artifact_id: *artifact_id.as_bytes(),
        artifact_version_id: *version_id.as_bytes(),
    }
}

fn upload_command(
    workspace_id: Uuid,
    proof: aw_application::task::Proof,
    operation_id: [u8; 16],
    body: &Value,
) -> Result<CreateUpload, TaskFailure> {
    let size = body
        .get("size_bytes")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    if size.len() > 19
        || !size.bytes().all(|byte| byte.is_ascii_digit())
        || (size.len() > 1 && size.starts_with('0'))
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let size_bytes: i64 = size.parse().map_err(|_| TaskFailure::InvalidRequest)?;
    let sha = body
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    let media = body
        .get("media_type")
        .and_then(Value::as_str)
        .ok_or(TaskFailure::InvalidRequest)?;
    Ok(CreateUpload {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        name: name.to_owned(),
        media_type: media.to_owned(),
        size_bytes,
        sha256_hex: sha.to_owned(),
        project_id: optional_uuid(body.get("project_id"))?.map(|id| *id.as_bytes()),
        artifact_id: optional_uuid(body.get("artifact_id"))?.map(|id| *id.as_bytes()),
        expected_artifact_revision: optional_revision(body.get("expected_artifact_revision"))?,
        folder_id: optional_uuid(body.get("folder_id"))?.map(|id| *id.as_bytes()),
        task_id: None,
        expected_task_revision: None,
        ownership: None,
    })
}

fn optional_revision(value: Option<&Value>) -> Result<Option<i64>, TaskFailure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(parse_revision(
            value.as_str().ok_or(TaskFailure::InvalidRequest)?,
        )?)),
    }
}

fn optional_uuid(value: Option<&Value>) -> Result<Option<Uuid>, TaskFailure> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let text = value.as_str().ok_or(TaskFailure::InvalidRequest)?;
            let id = Uuid::parse_str(text).map_err(|_| TaskFailure::InvalidRequest)?;
            if text != id.to_string() {
                return Err(TaskFailure::InvalidRequest);
            }
            Ok(Some(id))
        }
    }
}

fn octet(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or(value)
                .trim()
                .eq_ignore_ascii_case("application/octet-stream")
        })
}

type Response = axum::response::Response;
