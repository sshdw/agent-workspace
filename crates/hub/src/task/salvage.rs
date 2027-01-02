//! Salvage proposal and decision REST handlers.

use super::*;
use aw_application::task::{
    DecideSalvage, ProposeSalvage, ReconcileTaskRecovery, SalvageDecisionKind, SalvageGit,
};

fn required_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
    let text = String::deserialize(deserializer)?;
    artifact::canonical_id(&text)
}

fn present_git<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SalvageGitBody>, D::Error> {
    use serde::de::Error;
    let object = serde_json::Map::deserialize(deserializer)?;
    serde_json::from_value(Value::Object(object))
        .map(Some)
        .map_err(Error::custom)
}

fn present_strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchOrSnapshotBody {
    #[serde(deserialize_with = "required_id")]
    artifact_id: Uuid,
    #[serde(deserialize_with = "required_id")]
    artifact_version_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SalvageGitBody {
    #[serde(deserialize_with = "required_id")]
    repository_id: Uuid,
    #[serde(default, deserialize_with = "artifact::present_id")]
    worktree_id: Option<Uuid>,
    #[serde(default, deserialize_with = "artifact::present_name")]
    branch: Option<String>,
    #[serde(default, deserialize_with = "artifact::present_name")]
    commit: Option<String>,
    #[serde(default, deserialize_with = "present_strings")]
    dirty_paths: Option<Vec<String>>,
    #[serde(default, deserialize_with = "artifact::present_id")]
    evidence_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SalvageBody {
    #[serde(deserialize_with = "required_id")]
    recovery_id: Uuid,
    patch_or_snapshot: PatchOrSnapshotBody,
    reason: String,
    #[serde(default, deserialize_with = "present_git")]
    git: Option<SalvageGitBody>,
}

fn salvage_decision_kind<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<SalvageDecisionKind, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "accepted" => Ok(SalvageDecisionKind::Accepted),
        "rejected" => Ok(SalvageDecisionKind::Rejected),
        _ => Err(serde::de::Error::custom(
            "decision must be accepted or rejected",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SalvageDecisionBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    #[serde(deserialize_with = "artifact::revision")]
    expected_recovery_revision: i64,
    #[serde(deserialize_with = "salvage_decision_kind")]
    decision: SalvageDecisionKind,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileRecoveryBody {
    #[serde(deserialize_with = "artifact::revision")]
    expected_revision: i64,
    reason: String,
}

pub(super) async fn reconcile_task_recovery(
    State(state): State<health::HubState>,
    path: Result<Path<(String, String, String)>, PathRejection>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let prepared = match identity::prepare(&state, &headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if headers.contains_key(header::AUTHORIZATION)
        && headers.get_all(header::COOKIE).iter().any(|value| {
            value.to_str().map_or(true, |cookie| {
                cookie
                    .split(';')
                    .any(|part| part.trim().starts_with("__Host-aw_session="))
            })
        })
    {
        return task_fail(&prepared.request_id, TaskFailure::InvalidCredential);
    }
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (workspace_id, task_id, recovery_id) = match path
        .map_err(|_| TaskFailure::InvalidRequest)
        .and_then(|Path((workspace_id, task_id, recovery_id))| {
            Ok((
                page_uuid(&workspace_id)?,
                page_uuid(&task_id)?,
                page_uuid(&recovery_id)?,
            ))
        }) {
        Ok(ids) => ids,
        Err(error) => return task_fail(&request_id, error),
    };
    let body: ReconcileRecoveryBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .reconcile_task_recovery(ReconcileTaskRecovery {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                recovery_id: *recovery_id.as_bytes(),
                expected_revision: body.expected_revision,
                reason: body.reason,
            })
            .await,
    )
}

pub(super) async fn propose_salvage(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, recovery_id)): Path<(Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: SalvageBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    let git = body.git.map(|git| SalvageGit {
        repository_id: *git.repository_id.as_bytes(),
        worktree_id: git.worktree_id.map(|id| *id.as_bytes()),
        branch: git.branch,
        commit: git.commit,
        dirty_paths: git.dirty_paths,
        evidence_id: git.evidence_id.map(|id| *id.as_bytes()),
    });
    into_response(
        &request_id,
        state
            .tasks
            .propose_salvage(ProposeSalvage {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                path_recovery_id: *recovery_id.as_bytes(),
                body_recovery_id: *body.recovery_id.as_bytes(),
                artifact_id: *body.patch_or_snapshot.artifact_id.as_bytes(),
                artifact_version_id: *body.patch_or_snapshot.artifact_version_id.as_bytes(),
                reason: body.reason,
                git,
            })
            .await,
    )
}

pub(super) async fn decide_salvage(
    State(state): State<health::HubState>,
    Path((workspace_id, task_id, recovery_id, salvage_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let (request_id, proof, operation_id) = match mutation_preface(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let body: SalvageDecisionBody = match artifact::object_body(&bytes) {
        Ok(body) => body,
        Err(error) => return task_fail(&request_id, error),
    };
    into_response(
        &request_id,
        state
            .tasks
            .decide_salvage(DecideSalvage {
                proof,
                workspace_id: *workspace_id.as_bytes(),
                operation_id,
                task_id: *task_id.as_bytes(),
                recovery_id: *recovery_id.as_bytes(),
                salvage_id: *salvage_id.as_bytes(),
                expected_revision: body.expected_revision,
                expected_recovery_revision: body.expected_recovery_revision,
                decision: body.decision,
                reason: body.reason,
            })
            .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salvage_body_validates_strict_schema_shape() {
        let valid = br#"{
            "recovery_id": "11111111-1111-4111-8111-111111111111",
            "patch_or_snapshot": {
                "artifact_id": "22222222-2222-4222-8222-222222222222",
                "artifact_version_id": "33333333-3333-4333-8333-333333333333"
            },
            "reason": "Captured patch after disconnect"
        }"#;
        let parsed: SalvageBody = artifact::object_body(valid).expect("valid salvage");
        assert!(parsed.git.is_none());

        let with_git = br#"{
            "recovery_id": "11111111-1111-4111-8111-111111111111",
            "patch_or_snapshot": {
                "artifact_id": "22222222-2222-4222-8222-222222222222",
                "artifact_version_id": "33333333-3333-4333-8333-333333333333"
            },
            "reason": "Captured patch with git metadata",
            "git": {
                "repository_id": "44444444-4444-4444-8444-444444444444",
                "branch": "wip/salvage",
                "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "dirty_paths": ["src/main.rs"]
            }
        }"#;
        let parsed: SalvageBody = artifact::object_body(with_git).expect("valid salvage with git");
        assert!(parsed.git.is_some());

        for bad in [
            // Null git is not allowed (omit instead).
            br#"{
                "recovery_id": "11111111-1111-4111-8111-111111111111",
                "patch_or_snapshot": {
                    "artifact_id": "22222222-2222-4222-8222-222222222222",
                    "artifact_version_id": "33333333-3333-4333-8333-333333333333"
                },
                "reason": "x",
                "git": null
            }"#
            .as_slice(),
            // Extra field rejected.
            br#"{
                "recovery_id": "11111111-1111-4111-8111-111111111111",
                "patch_or_snapshot": {
                    "artifact_id": "22222222-2222-4222-8222-222222222222",
                    "artifact_version_id": "33333333-3333-4333-8333-333333333333"
                },
                "reason": "x",
                "extra": true
            }"#
            .as_slice(),
        ] {
            assert_eq!(
                artifact::object_body::<SalvageBody>(bad).err(),
                Some(TaskFailure::InvalidRequest)
            );
        }
    }

    #[test]
    fn salvage_decision_body_validates_strict_schema_shape() {
        let ok = br#"{
            "expected_revision": "1",
            "expected_recovery_revision": "2",
            "decision": "accepted",
            "reason": "Digest verified"
        }"#;
        let parsed: SalvageDecisionBody = artifact::object_body(ok).expect("valid decision");
        assert_eq!(parsed.expected_revision, 1);
        assert_eq!(parsed.expected_recovery_revision, 2);
        assert_eq!(parsed.decision, SalvageDecisionKind::Accepted);

        for bad in [
            br#"{"expected_revision":1,"expected_recovery_revision":"1","decision":"accepted","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"0","expected_recovery_revision":"1","decision":"accepted","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"1","expected_recovery_revision":"1","decision":"proposed","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"1","expected_recovery_revision":"1","decision":"rejected","reason":"x","extra":1}"#.as_slice(),
        ] {
            assert_eq!(
                artifact::object_body::<SalvageDecisionBody>(bad).err(),
                Some(TaskFailure::InvalidRequest)
            );
        }
    }

    #[test]
    fn reconcile_recovery_body_validates_strict_revision_reason_shape() {
        let ok = br#"{"expected_revision":"1","reason":"External effect confirmed"}"#;
        let parsed: ReconcileRecoveryBody = artifact::object_body(ok).expect("valid reconcile");
        assert_eq!(parsed.expected_revision, 1);
        assert_eq!(parsed.reason, "External effect confirmed");

        for bad in [
            br#"{"expected_revision":1,"reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"0","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"01","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"-1","reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"1"}"#.as_slice(),
            br#"{"reason":"x"}"#.as_slice(),
            br#"{"expected_revision":"1","reason":null}"#.as_slice(),
            br#"{"expected_revision":"1","reason":"x","extra":true}"#.as_slice(),
            br#"[]"#.as_slice(),
        ] {
            assert_eq!(
                artifact::object_body::<ReconcileRecoveryBody>(bad).err(),
                Some(TaskFailure::InvalidRequest)
            );
        }
    }
}
