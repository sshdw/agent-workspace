//! Transitions that the owner of a live attempt makes: block, unblock, fail. And those that
//! need no attempt: cancel, reopen, archive.

use super::*;
use aw_application::task::{
    BlockTask, FailTask, RetryTask, ReviewPolicy, TaskDecision, UnblockTask, UpdateTask,
};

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

fn present_priority<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i32>, D::Error> {
    let raw = i64::deserialize(deserializer)?;
    aw_domain::task::priority(raw)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("priority must be between 0 and 100"))
}

fn present_strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

fn present_values<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<Value>>, D::Error> {
    Vec::<Value>::deserialize(deserializer).map(Some)
}

fn present_nullable_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<Uuid>>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|text| artifact::canonical_id(&text))
        .transpose()
        .map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditReviewPolicyBody {
    require_review: bool,
    allowed_reviewer_kinds: Vec<String>,
    required_check_ids: Vec<String>,
    critical: bool,
}

fn present_review_policy<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ReviewPolicy>, D::Error> {
    use serde::de::Error;
    let object = serde_json::Map::deserialize(deserializer)?;
    let policy: EditReviewPolicyBody =
        serde_json::from_value(Value::Object(object)).map_err(Error::custom)?;
    Ok(Some(ReviewPolicy {
        require_review: policy.require_review,
        allowed_reviewer_kinds: policy.allowed_reviewer_kinds,
        required_check_ids: policy.required_check_ids,
        critical: policy.critical,
    }))
}

fn present_ownership<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Ownership>, D::Error> {
    ownership(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskEditBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    #[serde(default, deserialize_with = "artifact::present_name")]
    title: Option<String>,
    #[serde(default, deserialize_with = "artifact::present_name")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present_priority")]
    priority: Option<i32>,
    #[serde(default, deserialize_with = "present_strings")]
    acceptance_criteria: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_strings")]
    required_capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_nullable_id")]
    parent_task_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "present_review_policy")]
    review_policy: Option<ReviewPolicy>,
    #[serde(default, deserialize_with = "present_ownership")]
    ownership: Option<Ownership>,
    #[serde(default, deserialize_with = "present_values")]
    resource_requirements: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "present_values")]
    input_artifacts: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "present_values")]
    related: Option<Vec<Value>>,
}

pub(super) async fn update_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: TaskEditBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    let unsupported = body
        .resource_requirements
        .as_ref()
        .is_some_and(|items| !items.is_empty())
        || body
            .input_artifacts
            .as_ref()
            .is_some_and(|items| !items.is_empty())
        || body.related.as_ref().is_some_and(|items| !items.is_empty());
    into_response(
        &request_id,
        state
            .tasks
            .update_task(UpdateTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision: body.expected_revision,
                title: body.title,
                description: body.description,
                priority: body.priority,
                acceptance_criteria: body.acceptance_criteria,
                required_capabilities: body.required_capabilities,
                parent_task_id: body
                    .parent_task_id
                    .map(|parent| parent.map(|id| *id.as_bytes())),
                review_policy: body.review_policy,
                ownership: body.ownership,
                unsupported,
            })
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    reason: String,
    #[serde(default, deserialize_with = "artifact::present_id")]
    recovery_id: Option<Uuid>,
}

pub(super) async fn retry_task(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: RetryBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .retry_task(RetryTask {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
                recovery_id: body.recovery_id.map(|id| *id.as_bytes()),
            })
            .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_edit_body_enforces_strict_schema_and_tristate_parent() {
        let minimal: TaskEditBody =
            artifact::object_body(br#"{"expected_revision":"1"}"#).expect("minimal edit");
        assert_eq!(minimal.expected_revision, 1);
        assert!(minimal.parent_task_id.is_none());

        let clear_parent: TaskEditBody =
            artifact::object_body(br#"{"expected_revision":"2","parent_task_id":null}"#)
                .expect("null parent");
        assert_eq!(clear_parent.parent_task_id, Some(None));

        let parent = Uuid::new_v4();
        let set_parent: TaskEditBody = artifact::object_body(
            format!(r#"{{"expected_revision":"2","parent_task_id":"{parent}"}}"#).as_bytes(),
        )
        .expect("uuid parent");
        assert_eq!(set_parent.parent_task_id, Some(Some(parent)));

        // Unknown fields, null on non-nullable fields, bad priority, and arrays are rejected.
        assert!(
            artifact::object_body::<TaskEditBody>(br#"{"expected_revision":"1","unknown":true}"#)
                .is_err()
        );
        assert!(
            artifact::object_body::<TaskEditBody>(br#"{"expected_revision":"1","title":null}"#)
                .is_err()
        );
        assert!(
            artifact::object_body::<TaskEditBody>(br#"{"expected_revision":"1","priority":101}"#)
                .is_err()
        );
        assert!(artifact::object_body::<TaskEditBody>(br#"["1"]"#).is_err());
    }

    #[test]
    fn retry_body_enforces_strict_schema() {
        let ok: RetryBody =
            artifact::object_body(br#"{"expected_revision":"3","reason":"Requeue"}"#)
                .expect("valid retry");
        assert_eq!(ok.expected_revision, 3);
        assert!(ok.recovery_id.is_none());

        assert!(
            artifact::object_body::<RetryBody>(
                br#"{"expected_revision":"3","reason":"Requeue","extra":1}"#
            )
            .is_err()
        );
        assert!(
            artifact::object_body::<RetryBody>(
                br#"{"expected_revision":"3","reason":"Requeue","recovery_id":null}"#
            )
            .is_err()
        );
    }
}
