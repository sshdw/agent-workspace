//! Transitions that the owner of a live attempt makes: block, unblock, fail. And those that
//! need no attempt: cancel, reopen, archive.

use super::*;
use aw_application::task::{BlockTask, FailTask, TaskDecision, UnblockTask};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fence {
    attempt_id: String,
    lease_id: String,
    #[serde(deserialize_with = "artifact::revision")]
    generation: i64,
}

fn ownership<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Ownership, D::Error> {
    use serde::de::Error;
    // As an object, since Serde would also read the fields from an array.
    let object = serde_json::Map::deserialize(deserializer)?;
    let fence: Fence = serde_json::from_value(Value::Object(object)).map_err(Error::custom)?;
    Ownership::new(
        *artifact::canonical_id::<D::Error>(&fence.attempt_id)?.as_bytes(),
        *artifact::canonical_id::<D::Error>(&fence.lease_id)?.as_bytes(),
        fence.generation,
    )
    .ok_or_else(|| Error::custom("expected a positive generation"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockBody {
    #[serde(deserialize_with = "ownership")]
    ownership: Ownership,
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    reason: String,
    #[serde(default)]
    release_for_recovery: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnblockBody {
    #[serde(deserialize_with = "ownership")]
    ownership: Ownership,
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    context_version: String,
    #[serde(default, deserialize_with = "artifact::present_name")]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureBody {
    #[serde(deserialize_with = "ownership")]
    ownership: Ownership,
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    reason: String,
    #[serde(default, deserialize_with = "artifact::present_id")]
    checkpoint_id: Option<Uuid>,
}

pub(super) async fn block_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: BlockBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .block_task(BlockTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision: body.expected_revision,
                ownership: body.ownership,
                reason: body.reason,
                release: body.release_for_recovery,
            })
            .await,
    )
}

pub(super) async fn unblock_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: UnblockBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .unblock_task(UnblockTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision: body.expected_revision,
                ownership: body.ownership,
                context_version: body.context_version,
                reason: body.reason,
            })
            .await,
    )
}

pub(super) async fn fail_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: FailureBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .fail_task(FailTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision: body.expected_revision,
                ownership: body.ownership,
                reason: body.reason,
                checkpoint_id: body.checkpoint_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionReason {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    reason: String,
}

async fn decision(
    state: &health::HubState,
    (workspace_id, task_id): (Uuid, Uuid),
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<(String, TaskDecision), Response> {
    let (request_id, proof, operation_id) = mutation_preface(state, headers).await?;
    let body: RevisionReason = match artifact::object_body(bytes) {
        Ok(body) => body,
        Err(error) => return Err(task_fail(&request_id, error)),
    };
    let command = TaskDecision {
        proof,
        workspace_id: *workspace_id.as_bytes(),
        operation_id,
        task_id: *task_id.as_bytes(),
        expected_revision: body.expected_revision,
        reason: body.reason,
    };
    Ok((request_id, command))
}

pub(super) async fn cancel_task(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    match decision(&state, target, &headers, &bytes).await {
        Ok((request_id, command)) => {
            into_response(&request_id, state.tasks.cancel_task(command).await)
        }
        Err(response) => response,
    }
}

pub(super) async fn reopen_task(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    match decision(&state, target, &headers, &bytes).await {
        Ok((request_id, command)) => {
            into_response(&request_id, state.tasks.reopen_task(command).await)
        }
        Err(response) => response,
    }
}

pub(super) async fn archive_task(
    State(state): State<health::HubState>,
    Path(target): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    match decision(&state, target, &headers, &bytes).await {
        Ok((request_id, command)) => {
            into_response(&request_id, state.tasks.archive_task(command).await)
        }
        Err(response) => response,
    }
}
