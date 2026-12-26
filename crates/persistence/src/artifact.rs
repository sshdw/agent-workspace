//! Artifact upload, private staging, and digest-checked publication.
//! A crash after staging and before the version insert leaves the upload unpublished.

use std::path::PathBuf;

use aw_application::{
    artifact::{
        AbortUpload, ArchiveArtifact, ArchiveFolder, ArtifactStore, CreateFolder, CreateUpload,
        Download, PublishUpload, ReadArtifact, StageBytes, TombstoneVersion, UpdateArtifact,
        UpdateFolder,
    },
    operation::OperationKind,
    task::{ProofClass, TaskConflict, TaskFailure, TaskOutcome},
};
use aw_domain::identity::Action;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use subtle::ConstantTimeEq;
use time::Duration;
use uuid::Uuid;

use crate::local_store::{self, StoreError};
use crate::mutate::{self, Mutation};
use crate::task::{self, Gate};

const MAX_BLOB: i64 = 64 * 1024 * 1024;

/// The failure code of an upload its creator gave up. Storage keeps such an upload as
/// `failed`; the readback tells it apart from every other failure by this code.
const ABORTED: &str = "aborted";

#[derive(Clone)]
pub struct ArtifactAdapter {
    pool: PgPool,
    root: Option<PathBuf>,
}

impl ArtifactAdapter {
    pub fn new(pool: PgPool, root: Option<PathBuf>) -> Self {
        Self { pool, root }
    }

    fn root(&self) -> Result<&PathBuf, TaskFailure> {
        self.root.as_ref().ok_or(TaskFailure::Unavailable)
    }
}

impl ArtifactStore for ArtifactAdapter {
    async fn create_folder(&self, command: CreateFolder) -> Result<TaskOutcome, TaskFailure> {
        let name = checked_folder_name(&command.name)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let project_id = command.project_id.map(task::uuid_of);
        let parent_id = command.parent_folder_id.map(task::uuid_of);
        let digest = task::fingerprint(
            OperationKind::CreateFolder.as_str(),
            &json!({
                "name": name,
                "parent_folder_id": parent_id.map(|id| id.to_string()),
                "project_id": project_id.map(|id| id.to_string()),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the references.
        if !access.allows(Action::ArtifactsWrite) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::ArtifactsWrite,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        // The parent shares the scope of its child, so this gate covers both.
        let gate = task::disclosure::gate_scope(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            Action::ArtifactsWrite,
            at,
        )
        .await?;
        if gate != Gate::Allowed {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        if let Some(parent_id) = parent_id {
            require_parent(&mut tx, &access, workspace_id, project_id, parent_id, at).await?;
        }
        let folder_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.folders (
                workspace_id, folder_id, project_id, parent_folder_id, name, revision, created_at
             ) VALUES ($1, $2, $3, $4, $5, 1, $6)",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .bind(project_id)
        .bind(parent_id)
        .bind(name)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
             VALUES ($1, $2, 'folder', $3)",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateFolder,
                fingerprint: &digest,
                target_type: "folder",
                target_id: folder_id,
                project_id,
                status: 201,
                body: folder_body(folder_id, project_id, parent_id, name, 1, at),
                succeeded: true,
                action: "artifacts.write",
                version: 1,
                reason: None,
                event_type: Some("folder.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn update_folder(&self, command: UpdateFolder) -> Result<TaskOutcome, TaskFailure> {
        let name = command
            .name
            .as_deref()
            .map(checked_folder_name)
            .transpose()?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let folder_id = task::uuid_of(command.folder_id);
        let target = command
            .parent_folder_id
            .map(|parent| parent.map(task::uuid_of));
        let mut wanted = json!({
            "expected_revision": command.expected_revision,
            "folder_id": folder_id.to_string(),
            "name": name,
        });
        // Leaving the parent out and moving to the root are different requests.
        if let Some(target) = target {
            wanted["parent_folder_id"] = json!(target.map(|id| id.to_string()));
        }
        let digest = task::fingerprint(OperationKind::UpdateFolder.as_str(), &wanted)?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the folder.
        if !access.allows(Action::ArtifactsWrite) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) = replay_edit(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::ArtifactsWrite,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let folder = lock_folder(
            &mut tx,
            &access,
            workspace_id,
            folder_id,
            command.expected_revision,
            Action::ArtifactsWrite,
            at,
        )
        .await?;
        let project_id = folder.project_id;
        if let Some(Some(parent_id)) = target {
            require_parent(&mut tx, &access, workspace_id, project_id, parent_id, at).await?;
            // UNION drops repeated rows, so the walk visits each folder at most once and
            // ends even on damaged data. The workspace clock keeps the chain still.
            let cycle: bool = sqlx::query_scalar(
                "WITH RECURSIVE up (folder_id) AS (
                    SELECT $2::uuid
                    UNION
                    SELECT f.parent_folder_id
                    FROM up
                    JOIN aw.folders f ON f.workspace_id = $1 AND f.folder_id = up.folder_id
                    WHERE f.parent_folder_id IS NOT NULL AND up.folder_id <> $3
                 )
                 SELECT EXISTS (SELECT FROM up WHERE folder_id = $3)",
            )
            .bind(workspace_id)
            .bind(parent_id)
            .bind(folder_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            if cycle {
                return Err(TaskFailure::Conflict(TaskConflict::DependencyCycle));
            }
        }
        let parent = match target {
            Some(target) => target,
            None => folder.parent_id,
        };
        let name = name.unwrap_or(&folder.name);
        let created_at = folder.created_at;
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.folders
             SET name = $4,
                 parent_folder_id = CASE WHEN $5 THEN $6 ELSE parent_folder_id END,
                 revision = revision + 1
             WHERE workspace_id = $1 AND folder_id = $2 AND revision = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .bind(folder.revision)
        .bind(name)
        .bind(target.is_some())
        .bind(target.flatten())
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateFolder,
                fingerprint: &digest,
                target_type: "folder",
                target_id: folder_id,
                project_id,
                status: 200,
                body: folder_body(folder_id, project_id, parent, name, revision, created_at),
                succeeded: true,
                action: "artifacts.write",
                version: revision,
                reason: None,
                event_type: Some("folder.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn archive_folder(&self, command: ArchiveFolder) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let folder_id = task::uuid_of(command.folder_id);
        let digest = task::fingerprint(
            OperationKind::ArchiveFolder.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "folder_id": folder_id.to_string(),
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the folder.
        if !access.allows(Action::ArtifactsDelete) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) = replay_edit(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::ArtifactsDelete,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let folder = lock_folder(
            &mut tx,
            &access,
            workspace_id,
            folder_id,
            command.expected_revision,
            Action::ArtifactsDelete,
            at,
        )
        .await?;
        // Counts what the caller cannot see too, and does not say what was found. Every
        // writer that fills a folder takes the same workspace clock, so none can slip in.
        let occupied: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM aw.folders
                WHERE workspace_id = $1 AND parent_folder_id = $2 AND archived_at IS NULL
             ) OR EXISTS (
                SELECT FROM aw.artifacts
                WHERE workspace_id = $1 AND folder_id = $2 AND archived_at IS NULL
             )",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if occupied {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.folders SET archived_at = $4, revision = revision + 1
             WHERE workspace_id = $1 AND folder_id = $2 AND revision = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .bind(folder.revision)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.workspace_objects SET archived_at = $3
             WHERE workspace_id = $1 AND object_id = $2 AND object_type = 'folder'",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let mut body = folder_body(
            folder_id,
            folder.project_id,
            folder.parent_id,
            &folder.name,
            revision,
            folder.created_at,
        );
        body["archived_at"] = json!(task::format_ts(at));
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ArchiveFolder,
                fingerprint: &digest,
                target_type: "folder",
                target_id: folder_id,
                project_id: folder.project_id,
                status: 200,
                body,
                succeeded: true,
                action: "artifacts.delete",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: Some("folder.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn update_artifact(&self, command: UpdateArtifact) -> Result<TaskOutcome, TaskFailure> {
        let name = command.name.as_deref().map(checked_name).transpose()?;
        // The edit schema allows shorter names than the artifact schema does.
        if command.expected_revision < 1
            || name.as_ref().is_some_and(|name| name.chars().count() > 200)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let artifact_id = task::uuid_of(command.artifact_id);
        let target = command.folder_id.map(|folder| folder.map(task::uuid_of));
        let mut wanted = json!({
            "artifact_id": artifact_id.to_string(),
            "expected_revision": command.expected_revision,
            "name": name,
        });
        // Leaving the folder out and leaving the folder are different requests.
        if let Some(target) = target {
            wanted["folder_id"] = json!(target.map(|id| id.to_string()));
        }
        let digest = task::fingerprint(OperationKind::UpdateArtifact.as_str(), &wanted)?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the artifact.
        if !access.allows(Action::ArtifactsWrite) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) = replay_edit(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::ArtifactsWrite,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let mut artifact = lock_live(
            &mut tx,
            &access,
            workspace_id,
            artifact_id,
            Action::ArtifactsWrite,
            at,
        )
        .await?;
        // getArtifact does not show an artifact without a current version. Nor is it edited.
        let version_id = current_version(&mut tx, workspace_id, artifact_id)
            .await?
            .ok_or(TaskFailure::NotFound)?;
        if artifact.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let project_id = artifact.project_id;
        if let Some(Some(folder_id)) = target {
            require_parent(&mut tx, &access, workspace_id, project_id, folder_id, at).await?;
        }
        if let Some(name) = name {
            artifact.name = name;
        }
        if let Some(target) = target {
            artifact.folder_id = target;
        }
        artifact.revision = sqlx::query_scalar(
            "UPDATE aw.artifacts SET name = $4, folder_id = $5, revision = revision + 1
             WHERE workspace_id = $1 AND artifact_id = $2 AND revision = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(artifact.revision)
        .bind(&artifact.name)
        .bind(artifact.folder_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = artifact.revision;
        let body = written_artifact(
            &mut tx,
            &access,
            workspace_id,
            artifact,
            Some(version_id),
            at,
        )
        .await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateArtifact,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: artifact_id,
                project_id,
                status: 200,
                body,
                succeeded: true,
                action: "artifacts.write",
                version: revision,
                reason: None,
                event_type: Some("artifact.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn archive_artifact(&self, command: ArchiveArtifact) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let artifact_id = task::uuid_of(command.artifact_id);
        let digest = task::fingerprint(
            OperationKind::ArchiveArtifact.as_str(),
            &json!({
                "artifact_id": artifact_id.to_string(),
                "expected_revision": command.expected_revision,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the artifact.
        if !access.allows(Action::ArtifactsDelete) {
            return Err(TaskFailure::PermissionDenied);
        }
        if let Some(prior) = replay_edit(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::ArtifactsDelete,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let mut artifact = lock_live(
            &mut tx,
            &access,
            workspace_id,
            artifact_id,
            Action::ArtifactsDelete,
            at,
        )
        .await?;
        if artifact.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        // None if nothing was ever published or every version is withdrawn. Such an
        // artifact still occupies its folder, so it can be archived like any other.
        let version_id = current_version(&mut tx, workspace_id, artifact_id).await?;
        let project_id = artifact.project_id;
        // A pin keeps a version in use until it is released, as for a tombstone.
        let pinned: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM aw.artifact_pins p
                JOIN aw.artifact_versions v USING (workspace_id, artifact_version_id)
                WHERE p.workspace_id = $1 AND v.artifact_id = $2 AND p.released_at IS NULL)",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if pinned {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        artifact.revision = sqlx::query_scalar(
            "UPDATE aw.artifacts SET archived_at = $4, revision = revision + 1
             WHERE workspace_id = $1 AND artifact_id = $2 AND revision = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(artifact.revision)
        .bind(at)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "UPDATE aw.workspace_objects SET archived_at = $3
             WHERE workspace_id = $1 AND object_id = $2 AND object_type = 'artifact'",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        // No open upload can be published any more, so none keeps a quota slot. Staged
        // bytes stay for the storage cleanup.
        sqlx::query(
            "UPDATE aw.artifact_uploads
             SET state = 'failed', failure_code = 'artifact_archived', finished_at = $3
             WHERE workspace_id = $1 AND artifact_id = $2 AND state IN ('pending', 'staged')",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = artifact.revision;
        let mut body =
            written_artifact(&mut tx, &access, workspace_id, artifact, version_id, at).await?;
        body["status"] = json!("archived");
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ArchiveArtifact,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: artifact_id,
                project_id,
                status: 200,
                body,
                succeeded: true,
                action: "artifacts.delete",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: Some("artifact.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn create_upload(&self, command: CreateUpload) -> Result<TaskOutcome, TaskFailure> {
        let _ = self.root()?;
        let name = checked_name(&command.name)?;
        let media = checked_media(&command.media_type)?;
        let sha = decode_sha(&command.sha256_hex)?;
        if command.size_bytes < 0 {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.size_bytes > MAX_BLOB {
            return Err(TaskFailure::PayloadTooLarge);
        }
        if command.artifact_id.is_some() != command.expected_artifact_revision.is_some() {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.task_id.is_some() != command.expected_task_revision.is_some()
            || command.task_id.is_some() != command.ownership.is_some()
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let project_id = command.project_id.map(task::uuid_of);
        let artifact_id = command.artifact_id.map(task::uuid_of);
        let folder_id = command.folder_id.map(task::uuid_of);
        let task_id = command.task_id.map(task::uuid_of);
        let digest = task::fingerprint(
            OperationKind::CreateArtifactUpload.as_str(),
            &json!({
                "artifact_id": artifact_id.map(|id| id.to_string()),
                "expected_artifact_revision": command.expected_artifact_revision,
                "expected_task_revision": command.expected_task_revision,
                "folder_id": folder_id.map(|id| id.to_string()),
                "generation": command.ownership.as_ref().map(|item| item.generation),
                "media_type": media,
                "name": name,
                "project_id": project_id.map(|id| id.to_string()),
                "sha256": command.sha256_hex,
                "size_bytes": command.size_bytes,
                "task_id": task_id.map(|id| id.to_string()),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            aw_domain::identity::Action::ArtifactsRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let presented = credential_of(&access)?;
        let (artifact_id, revision, project_id) = if let Some(artifact_id) = artifact_id {
            let row = lock_artifact(&mut tx, workspace_id, artifact_id).await?;
            require_artifact(
                &mut tx,
                &access,
                workspace_id,
                row.project_id,
                aw_domain::identity::Action::ArtifactsWrite,
                at,
            )
            .await?;
            if row.revision != command.expected_artifact_revision.unwrap_or(0) || row.archived {
                return Err(TaskFailure::Conflict(TaskConflict::Revision));
            }
            (artifact_id, row.revision, row.project_id)
        } else {
            require_artifact(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                aw_domain::identity::Action::ArtifactsWrite,
                at,
            )
            .await?;
            let artifact_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO aw.artifacts (
                    workspace_id, artifact_id, project_id, folder_id, created_by_principal_id,
                    name, revision, created_at
                 ) VALUES ($1,$2,$3,$4,$5,$6,1,$7)",
            )
            .bind(workspace_id)
            .bind(artifact_id)
            .bind(project_id)
            .bind(folder_id)
            .bind(access.principal_id)
            .bind(&name)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            sqlx::query(
                "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
                 VALUES ($1, $2, 'artifact', $3)",
            )
            .bind(workspace_id)
            .bind(artifact_id)
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            (artifact_id, 1, project_id)
        };
        if let Some(folder_id) = folder_id {
            let folder_project: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT project_id FROM aw.folders WHERE workspace_id = $1 AND folder_id = $2 AND archived_at IS NULL",
            )
            .bind(workspace_id)
            .bind(folder_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(task::unavailable)?;
            if folder_project != Some(project_id) {
                return Err(TaskFailure::Unprocessable("invalid_reference"));
            }
        }
        let (attempt_id, generation) = if let Some(task_id) = task_id {
            fence_task(
                &mut tx,
                &access,
                workspace_id,
                task_id,
                command.expected_task_revision,
                command.ownership.as_ref(),
                at,
            )
            .await?
        } else {
            (None, None)
        };
        let personal: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_uploads
             WHERE workspace_id = $1 AND created_by_principal_id = $2 AND state IN ('pending', 'staged')",
        )
        .bind(workspace_id)
        .bind(access.principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let workspace_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_uploads
             WHERE workspace_id = $1 AND state IN ('pending', 'staged')",
        )
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if personal >= 4 || workspace_count >= 16 {
            return Err(TaskFailure::Conflict(TaskConflict::Quota));
        }
        let upload_id = Uuid::new_v4();
        let expires = at + Duration::hours(24);
        sqlx::query(
            "INSERT INTO aw.artifact_uploads (
                workspace_id, upload_id, artifact_id, created_by_principal_id, api_token_id, user_id,
                web_session_id, task_id, attempt_id, generation, expected_task_revision,
                expected_artifact_revision, expected_sha256, expected_byte_count, state, created_at, expires_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,'pending',$15,$16)",
        )
        .bind(workspace_id)
        .bind(upload_id)
        .bind(artifact_id)
        .bind(access.principal_id)
        .bind(presented.token_id)
        .bind(presented.user_id)
        .bind(presented.session_id)
        .bind(task_id)
        .bind(attempt_id)
        .bind(generation)
        .bind(command.expected_task_revision)
        .bind(revision)
        .bind(&sha)
        .bind(command.size_bytes)
        .bind(at)
        .bind(expires)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let body = upload_body(
            upload_id,
            expires,
            "awaiting_bytes",
            command.size_bytes,
            &command.sha256_hex,
        );
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateArtifactUpload,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: artifact_id,
                project_id,
                status: 201,
                body,
                succeeded: true,
                action: "artifacts.write",
                version: revision,
                reason: None,
                event_type: None,
                change: "created",
            },
            at,
        )
        .await
    }

    async fn stage_bytes(&self, command: StageBytes) -> Result<TaskOutcome, TaskFailure> {
        let root = self.root()?.clone();
        if command.bytes.len() as u64 > local_store::MAX_BLOB_BYTES {
            return Err(TaskFailure::PayloadTooLarge);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let upload_id = task::uuid_of(command.upload_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::StageArtifactBytes.as_str(),
            &json!({
                "byte_count": command.bytes.len(),
                "sha256": hex(&Sha256::digest(&command.bytes)),
                "upload_id": upload_id.to_string(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            aw_domain::identity::Action::ArtifactsRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let upload = lock_upload(&mut tx, workspace_id, upload_id).await?;
        if upload.principal_id != access.principal_id {
            return Err(TaskFailure::NotFound);
        }
        let artifact = lock_artifact(&mut tx, workspace_id, upload.artifact_id).await?;
        require_artifact(
            &mut tx,
            &access,
            workspace_id,
            artifact.project_id,
            aw_domain::identity::Action::ArtifactsWrite,
            at,
        )
        .await?;
        if artifact.archived
            || upload.expires <= at
            || matches!(upload.state.as_str(), "failed" | "expired" | "published")
        {
            return Err(TaskFailure::Conflict(TaskConflict::UploadState));
        }
        let actual = Sha256::digest(&command.bytes);
        let matches = command.bytes.len() as i64 == upload.size
            && bool::from(actual.as_slice().ct_eq(upload.sha.as_slice()));
        if !matches {
            mark_upload(
                &mut tx,
                workspace_id,
                upload_id,
                "failed",
                Some("integrity_mismatch"),
                at,
            )
            .await?;
            return finish_upload(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                upload.artifact_id,
                artifact,
                TaskFailure::Unprocessable("integrity_mismatch"),
                at,
            )
            .await;
        }
        let key = local_store::staging_key(workspace_id, upload_id);
        let write = local_store::write_new(&root, &key, &command.bytes);
        match write {
            Ok(()) => {}
            Err(StoreError::Exists) => {
                let stored = local_store::read_file(&root, &key).map_err(store_failure)?;
                if stored != command.bytes {
                    mark_upload(
                        &mut tx,
                        workspace_id,
                        upload_id,
                        "failed",
                        Some("integrity_mismatch"),
                        at,
                    )
                    .await?;
                    return finish_upload(
                        tx,
                        &access,
                        workspace_id,
                        operation_id,
                        &digest,
                        upload.artifact_id,
                        artifact,
                        TaskFailure::Unprocessable("integrity_mismatch"),
                        at,
                    )
                    .await;
                }
            }
            Err(error) => return Err(store_failure(error)),
        }
        if upload.state == "pending" {
            mark_upload(&mut tx, workspace_id, upload_id, "staged", None, at).await?;
        }
        let body = upload_body(
            upload_id,
            upload.expires,
            "staged",
            upload.size,
            &hex(&upload.sha),
        );
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::StageArtifactBytes,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: upload.artifact_id,
                project_id: artifact.project_id,
                status: 200,
                body,
                succeeded: true,
                action: "artifacts.write",
                version: artifact.revision,
                reason: None,
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn publish(&self, command: PublishUpload) -> Result<TaskOutcome, TaskFailure> {
        let root = self.root()?.clone();
        let workspace_id = task::uuid_of(command.workspace_id);
        let upload_id = task::uuid_of(command.upload_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::PublishArtifact.as_str(),
            &json!({
                "expected_artifact_revision": command.expected_artifact_revision,
                "expected_task_revision": command.expected_task_revision,
                "upload_id": upload_id.to_string(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            aw_domain::identity::Action::ArtifactsRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let upload = lock_upload(&mut tx, workspace_id, upload_id).await?;
        if upload.principal_id != access.principal_id {
            return Err(TaskFailure::NotFound);
        }
        let artifact = lock_artifact(&mut tx, workspace_id, upload.artifact_id).await?;
        require_artifact(
            &mut tx,
            &access,
            workspace_id,
            artifact.project_id,
            aw_domain::identity::Action::ArtifactsWrite,
            at,
        )
        .await?;
        if upload.state != "staged" || artifact.archived {
            return Err(TaskFailure::Conflict(TaskConflict::UploadState));
        }
        if let Some(expected) = command.expected_artifact_revision
            && expected != artifact.revision
        {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if artifact.revision != upload.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let staging = local_store::staging_key(workspace_id, upload_id);
        let blob = local_store::blob_key(workspace_id, &hex(&upload.sha)).map_err(store_failure)?;
        if let Err(error) =
            local_store::publish_digest(&root, &staging, &blob, &upload.sha, upload.size as u64)
        {
            if error == StoreError::Mismatch {
                mark_upload(
                    &mut tx,
                    workspace_id,
                    upload_id,
                    "failed",
                    Some("integrity_mismatch"),
                    at,
                )
                .await?;
                return finish_upload(
                    tx,
                    &access,
                    workspace_id,
                    operation_id,
                    &digest,
                    upload.artifact_id,
                    artifact,
                    TaskFailure::Unprocessable("integrity_mismatch"),
                    at,
                )
                .await;
            }
            return Err(store_failure(error));
        }
        let verified = local_store::read_digest(&root, &blob, &upload.sha, upload.size as u64)
            .map_err(store_failure)?;
        if verified.len() as i64 != upload.size {
            return Err(TaskFailure::Unprocessable("integrity_mismatch"));
        }
        let version_id = Uuid::new_v4();
        let next_version: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM aw.artifact_versions
             WHERE workspace_id = $1 AND artifact_id = $2",
        )
        .bind(workspace_id)
        .bind(upload.artifact_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "INSERT INTO aw.artifact_blobs (workspace_id, sha256, byte_count, state, verified_at)
             VALUES ($1, $2, $3, 'available', $4)
             ON CONFLICT (workspace_id, sha256) DO NOTHING",
        )
        .bind(workspace_id)
        .bind(&upload.sha)
        .bind(upload.size)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let blob_state: String = sqlx::query_scalar(
            "SELECT state FROM aw.artifact_blobs WHERE workspace_id = $1 AND sha256 = $2 FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(&upload.sha)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if blob_state != "available" {
            return Err(TaskFailure::Conflict(TaskConflict::UploadState));
        }
        sqlx::query(
            "INSERT INTO aw.artifact_versions (
                workspace_id, artifact_version_id, artifact_id, upload_id, version,
                published_by_principal_id, sha256, byte_count, media_type, published_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(upload.artifact_id)
        .bind(upload_id)
        .bind(next_version)
        .bind(access.principal_id)
        .bind(&upload.sha)
        .bind(upload.size)
        .bind(&upload.media)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "INSERT INTO aw.artifact_blob_refs (workspace_id, artifact_version_id, sha256)
             VALUES ($1, $2, $3)",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(&upload.sha)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        mark_upload(&mut tx, workspace_id, upload_id, "published", None, at).await?;
        let revision = bump_artifact(&mut tx, workspace_id, upload.artifact_id).await?;
        let body = version_body(
            upload.artifact_id,
            version_id,
            revision,
            &artifact.name,
            &upload.media,
            upload.size,
            &hex(&upload.sha),
            at,
            access.principal_id,
            &access.kind.to_string(),
            None,
        );
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::PublishArtifact,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: upload.artifact_id,
                project_id: artifact.project_id,
                status: 201,
                body,
                succeeded: true,
                action: "artifacts.write",
                version: revision,
                reason: None,
                event_type: artifact.project_id.map(|_| "artifact.published"),
                change: "created",
            },
            at,
        )
        .await
    }

    /// Gives up an unfinished upload and with it the quota slot, also past its deadline,
    /// since nothing else releases that slot. Staged bytes stay for the storage cleanup,
    /// so this needs no artifact store. The artifact itself does not change.
    async fn abort_upload(&self, command: AbortUpload) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let upload_id = task::uuid_of(command.upload_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::AbortArtifactUpload.as_str(),
            &json!({
                "reason": command.reason,
                "upload_id": upload_id.to_string(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        // Depends on the caller alone, so it says nothing about the upload.
        if !access.allows(Action::ArtifactsWrite) {
            return Err(TaskFailure::PermissionDenied);
        }
        // The answer has no body to find the upload by, so a replay is authorized here too.
        let upload = lock_upload(&mut tx, workspace_id, upload_id).await?;
        if upload.principal_id != access.principal_id {
            return Err(TaskFailure::NotFound);
        }
        let artifact = lock_artifact(&mut tx, workspace_id, upload.artifact_id).await?;
        require_artifact(
            &mut tx,
            &access,
            workspace_id,
            artifact.project_id,
            Action::ArtifactsWrite,
            at,
        )
        .await?;
        if let Some(prior) =
            task::replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if !matches!(upload.state.as_str(), "pending" | "staged") {
            return Err(TaskFailure::Conflict(TaskConflict::UploadState));
        }
        mark_upload(
            &mut tx,
            workspace_id,
            upload_id,
            "failed",
            Some(ABORTED),
            at,
        )
        .await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::AbortArtifactUpload,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: upload.artifact_id,
                project_id: artifact.project_id,
                status: 204,
                body: json!({}),
                succeeded: true,
                action: "artifacts.write",
                version: artifact.revision,
                reason: Some(command.reason.as_str()),
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn read_version(&self, command: ReadArtifact) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let artifact_id = task::uuid_of(command.artifact_id);
        let version_id = task::uuid_of(command.artifact_version_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let Some(body) =
            load_version(&mut tx, &access, workspace_id, artifact_id, version_id, at).await?
        else {
            return Err(TaskFailure::NotFound);
        };
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn download(&self, command: ReadArtifact) -> Result<Download, TaskFailure> {
        let root = self.root()?.clone();
        let workspace_id = task::uuid_of(command.workspace_id);
        let artifact_id = task::uuid_of(command.artifact_id);
        let version_id = task::uuid_of(command.artifact_version_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let row = sqlx::query(
            "SELECT a.project_id, a.archived_at IS NOT NULL, v.sha256, v.byte_count, v.withdrawn_at IS NOT NULL,
                    b.state
             FROM aw.artifact_versions v
             JOIN aw.artifacts a ON a.workspace_id = v.workspace_id AND a.artifact_id = v.artifact_id
             JOIN aw.artifact_blobs b ON b.workspace_id = v.workspace_id AND b.sha256 = v.sha256
             WHERE v.workspace_id = $1 AND v.artifact_id = $2 AND v.artifact_version_id = $3",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(version_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some(row) = row else {
            return Err(TaskFailure::NotFound);
        };
        let project_id: Option<Uuid> = row.try_get(0).map_err(task::unavailable)?;
        let archived: bool = row.try_get(1).map_err(task::unavailable)?;
        let sha: Vec<u8> = row.try_get(2).map_err(task::unavailable)?;
        let size: i64 = row.try_get(3).map_err(task::unavailable)?;
        let withdrawn: bool = row.try_get(4).map_err(task::unavailable)?;
        let state: String = row.try_get(5).map_err(task::unavailable)?;
        if archived || withdrawn {
            return Err(TaskFailure::NotFound);
        }
        require_artifact(
            &mut tx,
            &access,
            workspace_id,
            project_id,
            aw_domain::identity::Action::ArtifactsRead,
            at,
        )
        .await?;
        if state != "available" {
            return Err(TaskFailure::Unprocessable("integrity_mismatch"));
        }
        let key = local_store::blob_key(workspace_id, &hex(&sha)).map_err(store_failure)?;
        let bytes = local_store::read_digest(&root, &key, &sha, size as u64).map_err(|error| {
            if error == StoreError::Mismatch {
                TaskFailure::Unprocessable("integrity_mismatch")
            } else {
                store_failure(error)
            }
        })?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(Download { bytes })
    }

    async fn tombstone(&self, command: TombstoneVersion) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 || checked_reason(&command.reason).is_err() {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let artifact_id = task::uuid_of(command.artifact_id);
        let version_id = task::uuid_of(command.artifact_version_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::TombstoneArtifact.as_str(),
            &json!({
                "artifact_id": artifact_id.to_string(),
                "artifact_version_id": version_id.to_string(),
                "expected_revision": command.expected_revision,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            aw_domain::identity::Action::ArtifactsRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let artifact = lock_artifact(&mut tx, workspace_id, artifact_id).await?;
        require_artifact(
            &mut tx,
            &access,
            workspace_id,
            artifact.project_id,
            aw_domain::identity::Action::ArtifactsDelete,
            at,
        )
        .await?;
        if artifact.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let row = sqlx::query(
            "SELECT v.sha256, v.byte_count, v.media_type, v.published_at, v.withdrawn_at IS NOT NULL,
                    v.published_by_principal_id, p.kind
             FROM aw.artifact_versions v
             JOIN aw.principals p ON p.workspace_id = v.workspace_id AND p.principal_id = v.published_by_principal_id
             WHERE v.workspace_id = $1 AND v.artifact_id = $2 AND v.artifact_version_id = $3
             FOR UPDATE OF v",
        )
        .bind(workspace_id)
        .bind(artifact_id)
        .bind(version_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some(row) = row else {
            return Err(TaskFailure::NotFound);
        };
        let withdrawn: bool = row.try_get(4).map_err(task::unavailable)?;
        if withdrawn {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let pinned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_pins
             WHERE workspace_id = $1 AND artifact_version_id = $2 AND released_at IS NULL",
        )
        .bind(workspace_id)
        .bind(version_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if pinned > 0 {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        sqlx::query(
            "UPDATE aw.artifact_versions SET withdrawn_at = $3
             WHERE workspace_id = $1 AND artifact_version_id = $2",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = bump_artifact(&mut tx, workspace_id, artifact_id).await?;
        let sha: Vec<u8> = row.try_get(0).map_err(task::unavailable)?;
        let size: i64 = row.try_get(1).map_err(task::unavailable)?;
        let media: String = row.try_get(2).map_err(task::unavailable)?;
        let published: time::OffsetDateTime = row.try_get(3).map_err(task::unavailable)?;
        let author_id: Uuid = row.try_get(5).map_err(task::unavailable)?;
        let author_kind: String = row.try_get(6).map_err(task::unavailable)?;
        let body = version_body(
            artifact_id,
            version_id,
            revision,
            &artifact.name,
            &media,
            size,
            &hex(&sha),
            published,
            author_id,
            &author_kind,
            Some(at),
        );
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::TombstoneArtifact,
                fingerprint: &digest,
                target_type: "artifact",
                target_id: artifact_id,
                project_id: artifact.project_id,
                status: 200,
                body,
                succeeded: true,
                action: "artifacts.delete",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: artifact.project_id.map(|_| "artifact.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }
}

struct ArtifactRow {
    project_id: Option<Uuid>,
    revision: i64,
    name: String,
    /// The artifact itself or the folder that holds it is archived.
    archived: bool,
}

struct FolderRow {
    project_id: Option<Uuid>,
    /// Absent when the parent is archived or hidden from the caller.
    parent_id: Option<Uuid>,
    name: String,
    revision: i64,
    created_at: time::OffsetDateTime,
}

struct UploadRow {
    artifact_id: Uuid,
    principal_id: Uuid,
    sha: Vec<u8>,
    size: i64,
    state: String,
    expires: time::OffsetDateTime,
    expected_revision: i64,
    media: String,
}

async fn lock_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    artifact_id: Uuid,
) -> Result<ArtifactRow, TaskFailure> {
    let row = sqlx::query(
        "SELECT a.project_id, a.revision, a.name,
                a.archived_at IS NOT NULL OR EXISTS (
                    SELECT FROM aw.folders f
                    WHERE f.workspace_id = a.workspace_id AND f.folder_id = a.folder_id
                      AND f.archived_at IS NOT NULL)
         FROM aw.artifacts a
         WHERE a.workspace_id = $1 AND a.artifact_id = $2
         FOR UPDATE OF a",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    Ok(ArtifactRow {
        project_id: row.try_get(0).map_err(task::unavailable)?,
        revision: row.try_get(1).map_err(task::unavailable)?,
        name: row.try_get(2).map_err(task::unavailable)?,
        archived: row.try_get(3).map_err(task::unavailable)?,
    })
}

async fn lock_upload(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    upload_id: Uuid,
) -> Result<UploadRow, TaskFailure> {
    let row = sqlx::query(
        "SELECT artifact_id, created_by_principal_id, expected_sha256, expected_byte_count,
                state, expires_at, expected_artifact_revision
         FROM aw.artifact_uploads
         WHERE workspace_id = $1 AND upload_id = $2
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(upload_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    Ok(UploadRow {
        artifact_id: row.try_get(0).map_err(task::unavailable)?,
        principal_id: row.try_get(1).map_err(task::unavailable)?,
        sha: row.try_get(2).map_err(task::unavailable)?,
        size: row.try_get(3).map_err(task::unavailable)?,
        state: row.try_get(4).map_err(task::unavailable)?,
        expires: row.try_get(5).map_err(task::unavailable)?,
        expected_revision: row.try_get(6).map_err(task::unavailable)?,
        media: "application/octet-stream".to_owned(),
    })
}

async fn mark_upload(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    upload_id: Uuid,
    state: &str,
    failure: Option<&str>,
    at: time::OffsetDateTime,
) -> Result<(), TaskFailure> {
    let finished = matches!(state, "published" | "failed" | "expired");
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET state = $3, failure_code = $4, finished_at = CASE WHEN $5 THEN $6 ELSE finished_at END
         WHERE workspace_id = $1 AND upload_id = $2",
    )
    .bind(workspace_id)
    .bind(upload_id)
    .bind(state)
    .bind(failure)
    .bind(finished)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

async fn bump_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    artifact_id: Uuid,
) -> Result<i64, TaskFailure> {
    sqlx::query_scalar(
        "UPDATE aw.artifacts SET revision = revision + 1
         WHERE workspace_id = $1 AND artifact_id = $2 RETURNING revision",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)
}

/// Locks a live artifact the caller may act on. An unknown, archived or hidden artifact
/// is one and the same failure.
async fn lock_live(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    artifact_id: Uuid,
    action: Action,
    at: time::OffsetDateTime,
) -> Result<ArtifactTarget, TaskFailure> {
    lock_artifact(tx, workspace_id, artifact_id).await?;
    let artifact = artifact_target(tx, workspace_id, artifact_id).await?;
    require_artifact(tx, access, workspace_id, artifact.project_id, action, at).await?;
    Ok(artifact)
}

/// The artifact as its reader sees it, without a folder that this caller cannot read.
async fn written_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    mut artifact: ArtifactTarget,
    version_id: Option<Uuid>,
    at: time::OffsetDateTime,
) -> Result<Value, TaskFailure> {
    if let Some(folder_id) = artifact.folder_id
        && !folder_readable(tx, access, workspace_id, folder_id, at).await?
    {
        artifact.folder_id = None;
    }
    // The deadline limits how long a paged read stays valid; a write has no use for it.
    let mut deadline = at;
    render_artifact(
        tx,
        access,
        workspace_id,
        &artifact,
        version_id,
        at,
        &mut deadline,
    )
    .await
}

/// The first result of a folder or artifact edit, for a caller who may still make it. A
/// containing folder the caller can no longer read is reported as absent.
async fn replay_edit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    at: time::OffsetDateTime,
    action: Action,
) -> Result<Option<TaskOutcome>, TaskFailure> {
    let Some(mut prior) =
        mutate::replay_authorized(tx, access, workspace_id, operation_id, digest, at, action)
            .await?
    else {
        return Ok(None);
    };
    let mut body: Value =
        serde_json::from_str(&prior.body_json).map_err(|_| TaskFailure::Unavailable)?;
    // A folder body names the folder itself in `folder_id`.
    let link = if body.get("artifact_id").is_some() {
        "folder_id"
    } else {
        "parent_folder_id"
    };
    let parent = body[link].as_str().and_then(|id| Uuid::parse_str(id).ok());
    if let Some(parent) = parent
        && !folder_readable(tx, access, workspace_id, parent, at).await?
    {
        body[link] = Value::Null;
        prior.body_json = body.to_string();
    }
    Ok(Some(prior))
}

/// Locks a live folder the caller may act on, at the revision the caller saw. An
/// unknown, archived or hidden folder is one and the same failure.
async fn lock_folder(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    folder_id: Uuid,
    expected_revision: i64,
    action: Action,
    at: time::OffsetDateTime,
) -> Result<FolderRow, TaskFailure> {
    let row = sqlx::query(
        "SELECT f.project_id, f.name, f.revision, f.created_at, parent.folder_id AS parent_id
         FROM aw.folders f
         LEFT JOIN aw.folders parent
           ON parent.workspace_id = f.workspace_id
          AND parent.folder_id = f.parent_folder_id
          AND parent.archived_at IS NULL
         WHERE f.workspace_id = $1 AND f.folder_id = $2 AND f.archived_at IS NULL
         FOR UPDATE OF f",
    )
    .bind(workspace_id)
    .bind(folder_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    let project_id: Option<Uuid> = row.try_get("project_id").map_err(task::unavailable)?;
    require_artifact(tx, access, workspace_id, project_id, action, at).await?;
    let revision: i64 = row.try_get("revision").map_err(task::unavailable)?;
    if revision != expected_revision {
        return Err(TaskFailure::Conflict(TaskConflict::Revision));
    }
    let parent_id = match row.try_get("parent_id").map_err(task::unavailable)? {
        Some(id) if folder_readable(tx, access, workspace_id, id, at).await? => Some(id),
        _ => None,
    };
    Ok(FolderRow {
        project_id,
        parent_id,
        name: row.try_get("name").map_err(task::unavailable)?,
        revision,
        created_at: row.try_get("created_at").map_err(task::unavailable)?,
    })
}

/// A parent must be live, readable and in the scope of its child. An unknown,
/// archived, hidden or cross-scope parent is one and the same failure.
async fn require_parent(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    parent_id: Uuid,
    at: time::OffsetDateTime,
) -> Result<(), TaskFailure> {
    let gate = task::disclosure::gate_scope(
        tx,
        access,
        workspace_id,
        project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM aw.folders
            WHERE workspace_id = $1 AND folder_id = $2 AND archived_at IS NULL
              AND project_id IS NOT DISTINCT FROM $3)",
    )
    .bind(workspace_id)
    .bind(parent_id)
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    if gate == Gate::Allowed && live {
        Ok(())
    } else {
        Err(TaskFailure::Unprocessable("invalid_reference"))
    }
}

/// Whether the caller may see this folder ID, by the scope the folder belongs to.
async fn folder_readable(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    folder_id: Uuid,
    at: time::OffsetDateTime,
) -> Result<bool, TaskFailure> {
    let scope: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT project_id FROM aw.folders WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(workspace_id)
    .bind(folder_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(project_id) = scope else {
        return Ok(false);
    };
    let gate = task::disclosure::gate_scope(
        tx,
        access,
        workspace_id,
        project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?;
    Ok(gate == Gate::Allowed)
}

async fn require_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    action: aw_domain::identity::Action,
    at: time::OffsetDateTime,
) -> Result<(), TaskFailure> {
    let gate =
        task::disclosure::gate_scope(tx, access, workspace_id, project_id, action, at).await?;
    task::apply_gate(gate)
}

async fn fence_task(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    task_id: Uuid,
    expected_revision: Option<i64>,
    ownership: Option<&aw_application::artifact::ArtifactOwnership>,
    at: time::OffsetDateTime,
) -> Result<(Option<Uuid>, Option<i64>), TaskFailure> {
    let row = sqlx::query(
        "SELECT project_id, revision FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2 FOR SHARE",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    let project_id: Uuid = row.try_get(0).map_err(task::unavailable)?;
    let revision: i64 = row.try_get(1).map_err(task::unavailable)?;
    require_artifact(
        tx,
        access,
        workspace_id,
        Some(project_id),
        aw_domain::identity::Action::ArtifactsWrite,
        at,
    )
    .await?;
    if Some(revision) != expected_revision {
        return Err(TaskFailure::Conflict(TaskConflict::Revision));
    }
    let Some(ownership) = ownership else {
        return Ok((None, None));
    };
    let live = sqlx::query(
        "SELECT l.lease_id, l.attempt_id, l.generation, a.owner_principal_id
         FROM aw.task_leases l
         JOIN aw.task_attempts a ON a.workspace_id = l.workspace_id AND a.attempt_id = l.attempt_id
         WHERE l.workspace_id = $1 AND l.task_id = $2 AND l.ended_at IS NULL",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(live) = live else {
        return Err(TaskFailure::Conflict(TaskConflict::StaleFence));
    };
    let lease_id: Uuid = live.try_get(0).map_err(task::unavailable)?;
    let attempt_id: Uuid = live.try_get(1).map_err(task::unavailable)?;
    let generation: i64 = live.try_get(2).map_err(task::unavailable)?;
    let owner: Uuid = live.try_get(3).map_err(task::unavailable)?;
    if lease_id != task::uuid_of(ownership.lease_id)
        || attempt_id != task::uuid_of(ownership.attempt_id)
        || generation != ownership.generation
        || owner != access.principal_id
    {
        return Err(TaskFailure::Conflict(TaskConflict::StaleFence));
    }
    Ok((Some(attempt_id), Some(generation)))
}

#[allow(clippy::too_many_arguments)]
async fn finish_upload(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    artifact_id: Uuid,
    artifact: ArtifactRow,
    failure: TaskFailure,
    at: time::OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    mutate::commit(
        tx,
        access,
        workspace_id,
        operation_id,
        Mutation {
            kind: OperationKind::StageArtifactBytes,
            fingerprint: digest,
            target_type: "artifact",
            target_id: artifact_id,
            project_id: artifact.project_id,
            status: failure.status(),
            body: task::failure_body(failure),
            succeeded: false,
            action: "artifacts.write",
            version: artifact.revision,
            reason: None,
            event_type: None,
            change: "updated",
        },
        at,
    )
    .await
}

async fn load_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    artifact_id: Uuid,
    version_id: Uuid,
    at: time::OffsetDateTime,
) -> Result<Option<Value>, TaskFailure> {
    let row = sqlx::query(
        "SELECT a.project_id, a.name, a.revision, a.archived_at IS NOT NULL, v.sha256, v.byte_count,
                v.media_type, v.published_at, v.withdrawn_at, v.published_by_principal_id
         FROM aw.artifact_versions v
         JOIN aw.artifacts a ON a.workspace_id = v.workspace_id AND a.artifact_id = v.artifact_id
         WHERE v.workspace_id = $1 AND v.artifact_id = $2 AND v.artifact_version_id = $3",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .bind(version_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let project_id: Option<Uuid> = row.try_get(0).map_err(task::unavailable)?;
    let archived: bool = row.try_get(3).map_err(task::unavailable)?;
    if archived {
        return Ok(None);
    }
    require_artifact(
        tx,
        access,
        workspace_id,
        project_id,
        aw_domain::identity::Action::ArtifactsRead,
        at,
    )
    .await?;
    let name: String = row.try_get(1).map_err(task::unavailable)?;
    let revision: i64 = row.try_get(2).map_err(task::unavailable)?;
    let sha: Vec<u8> = row.try_get(4).map_err(task::unavailable)?;
    let size: i64 = row.try_get(5).map_err(task::unavailable)?;
    let media: Option<String> = row.try_get(6).map_err(task::unavailable)?;
    let published: time::OffsetDateTime = row.try_get(7).map_err(task::unavailable)?;
    let withdrawn: Option<time::OffsetDateTime> = row.try_get(8).map_err(task::unavailable)?;
    let author_id: Uuid = row.try_get(9).map_err(task::unavailable)?;
    let author_kind: String = sqlx::query_scalar(
        "SELECT kind FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(author_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(Some(version_body(
        artifact_id,
        version_id,
        revision,
        &name,
        media.as_deref().unwrap_or("application/octet-stream"),
        size,
        &hex(&sha),
        published,
        author_id,
        &author_kind,
        withdrawn,
    )))
}

#[allow(clippy::too_many_arguments)]
fn version_body(
    artifact_id: Uuid,
    version_id: Uuid,
    revision: i64,
    name: &str,
    media: &str,
    size: i64,
    sha: &str,
    published: time::OffsetDateTime,
    author_id: Uuid,
    author_kind: &str,
    withdrawn: Option<time::OffsetDateTime>,
) -> Value {
    version_metadata(
        artifact_id,
        version_id,
        revision,
        name,
        media,
        size,
        sha,
        published,
        json!({ "principal_id": author_id.to_string(), "kind": author_kind }),
        withdrawn,
    )
}

pub(crate) struct ArtifactTarget {
    pub(crate) id: Uuid,
    pub(crate) project_id: Option<Uuid>,
    pub(crate) folder_id: Option<Uuid>,
    pub(crate) created_by_principal_id: Uuid,
    pub(crate) name: String,
    pub(crate) revision: i64,
}

pub(crate) async fn artifact_target(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    artifact_id: Uuid,
) -> Result<ArtifactTarget, TaskFailure> {
    let row = sqlx::query(
        "SELECT project_id, folder_id, created_by_principal_id, name, revision
         FROM aw.artifacts
         WHERE workspace_id = $1 AND artifact_id = $2 AND archived_at IS NULL",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(ArtifactTarget {
        id: artifact_id,
        project_id: row.try_get(0).map_err(task::unavailable)?,
        folder_id: row.try_get(1).map_err(task::unavailable)?,
        created_by_principal_id: row.try_get(2).map_err(task::unavailable)?,
        name: row.try_get(3).map_err(task::unavailable)?,
        revision: row.try_get(4).map_err(task::unavailable)?,
    })
}

/// The latest version that is not withdrawn, if there is one.
async fn current_version(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    workspace_id: Uuid,
    artifact_id: Uuid,
) -> Result<Option<Uuid>, TaskFailure> {
    sqlx::query_scalar(
        "SELECT artifact_version_id
         FROM aw.artifact_versions
         WHERE workspace_id = $1 AND artifact_id = $2 AND withdrawn_at IS NULL
         ORDER BY version DESC
         LIMIT 1",
    )
    .bind(workspace_id)
    .bind(artifact_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)
}

pub(crate) async fn artifact_detail(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    artifact: &ArtifactTarget,
    at: time::OffsetDateTime,
    deadline: &mut time::OffsetDateTime,
) -> Result<String, TaskFailure> {
    let current_version_id = current_version(tx, workspace_id, artifact.id)
        .await?
        .ok_or(TaskFailure::NotFound)?;
    let body = render_artifact(
        tx,
        access,
        workspace_id,
        artifact,
        Some(current_version_id),
        at,
        deadline,
    )
    .await?;
    serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)
}

pub(crate) struct UploadTarget {
    pub(crate) project_id: Option<Uuid>,
    upload_id: Uuid,
    /// As stored, except that an aborted upload is `aborted` rather than `failed`.
    state: String,
    expires: time::OffsetDateTime,
    size: i64,
    sha: Vec<u8>,
}

/// An upload is private to the exact credential that created it: the same API
/// token, or the same web session. Anything else reads as absent.
pub(crate) async fn upload_target(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    upload_id: Uuid,
) -> Result<UploadTarget, TaskFailure> {
    let presented = credential_of(access)?;
    let row = sqlx::query(
        "SELECT a.project_id, u.expires_at, u.expected_byte_count, u.expected_sha256,
                CASE WHEN u.state = 'failed' AND u.failure_code = $6
                     THEN 'aborted' ELSE u.state END AS state
         FROM aw.artifact_uploads u
         JOIN aw.artifacts a
           ON a.workspace_id = u.workspace_id AND a.artifact_id = u.artifact_id
         WHERE u.workspace_id = $1 AND u.upload_id = $2 AND a.archived_at IS NULL
           AND u.created_by_principal_id = $3
           AND u.api_token_id IS NOT DISTINCT FROM $4
           AND u.web_session_id IS NOT DISTINCT FROM $5",
    )
    .bind(workspace_id)
    .bind(upload_id)
    .bind(access.principal_id)
    .bind(presented.token_id)
    .bind(presented.session_id)
    .bind(ABORTED)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(UploadTarget {
        project_id: row.try_get("project_id").map_err(task::unavailable)?,
        upload_id,
        state: row.try_get("state").map_err(task::unavailable)?,
        expires: row.try_get("expires_at").map_err(task::unavailable)?,
        size: row
            .try_get("expected_byte_count")
            .map_err(task::unavailable)?,
        sha: row.try_get("expected_sha256").map_err(task::unavailable)?,
    })
}

impl UploadTarget {
    pub(crate) fn project(
        &self,
        at: time::OffsetDateTime,
        deadline: &mut time::OffsetDateTime,
    ) -> String {
        // An unfinished intent expires by clock even if no job has marked it.
        let status = match self.state.as_str() {
            "pending" | "staged" if self.expires <= at => "expired",
            "pending" => {
                *deadline = (*deadline).min(self.expires);
                "awaiting_bytes"
            }
            "staged" => {
                *deadline = (*deadline).min(self.expires);
                "staged"
            }
            other => other,
        };
        upload_body(
            self.upload_id,
            self.expires,
            status,
            self.size,
            &hex(&self.sha),
        )
        .to_string()
    }
}

fn folder_body(
    id: Uuid,
    project_id: Option<Uuid>,
    parent: Option<Uuid>,
    name: &str,
    revision: i64,
    created_at: time::OffsetDateTime,
) -> Value {
    let mut body = json!({
        "folder_id": id.to_string(),
        "name": name,
        "revision": revision.to_string(),
        "created_at": task::format_ts(created_at),
        "parent_folder_id": parent.map(|id| id.to_string()),
    });
    if let Some(project_id) = project_id {
        body["project_id"] = json!(project_id.to_string());
    }
    body
}

pub(crate) struct FolderPage<'a> {
    pub workspace: Uuid,
    /// Every project the actor may read, independent of the requested filter.
    pub projects: &'a [Uuid],
    pub include_workspace_level: bool,
    pub project_id: Option<Uuid>,
    pub after: Option<(time::OffsetDateTime, Uuid)>,
    pub limit: i64,
}

pub(crate) async fn folder_page_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    page: FolderPage<'_>,
) -> Result<(Vec<(time::OffsetDateTime, Uuid, Value)>, bool), TaskFailure> {
    // A parent the actor cannot read is reported as absent: the self-join applies
    // the same live-and-visible predicate that admits a listed folder.
    let rows = sqlx::query(
        "SELECT f.folder_id, f.project_id, f.name, f.revision, f.created_at,
                parent.folder_id AS parent_folder_id
         FROM aw.folders f
         LEFT JOIN aw.folders parent
           ON parent.workspace_id = f.workspace_id
          AND parent.folder_id = f.parent_folder_id
          AND parent.archived_at IS NULL
          AND (parent.project_id = ANY($2) OR ($3 AND parent.project_id IS NULL))
         WHERE f.workspace_id = $1
           AND f.archived_at IS NULL
           AND (f.project_id = ANY($2) OR ($3 AND f.project_id IS NULL))
           AND ($4::uuid IS NULL OR f.project_id = $4)
           AND ($5::timestamptz IS NULL
                OR f.created_at < $5
                OR (f.created_at = $5 AND f.folder_id > $6))
         ORDER BY f.created_at DESC, f.folder_id ASC
         LIMIT $7",
    )
    .bind(page.workspace)
    .bind(page.projects)
    .bind(page.include_workspace_level)
    .bind(page.project_id)
    .bind(page.after.map(|(created_at, _)| created_at))
    .bind(page.after.map(|(_, id)| id))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let limit = page.limit as usize;
    let has_more = rows.len() > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit));
    for row in rows.into_iter().take(limit) {
        let id: Uuid = row.try_get("folder_id").map_err(task::unavailable)?;
        let created_at: time::OffsetDateTime =
            row.try_get("created_at").map_err(task::unavailable)?;
        let project_id: Option<Uuid> = row.try_get("project_id").map_err(task::unavailable)?;
        let parent: Option<Uuid> = row.try_get("parent_folder_id").map_err(task::unavailable)?;
        let name: String = row.try_get("name").map_err(task::unavailable)?;
        let revision: i64 = row.try_get("revision").map_err(task::unavailable)?;
        let body = folder_body(id, project_id, parent, &name, revision, created_at);
        items.push((created_at, id, body));
    }
    Ok((items, has_more))
}

pub(crate) struct ArtifactPage<'a> {
    pub workspace: Uuid,
    pub projects: &'a [Uuid],
    pub include_workspace_level: bool,
    pub task_id: Option<Uuid>,
    pub after: Option<(time::OffsetDateTime, Uuid)>,
    pub limit: i64,
}

pub(crate) async fn artifact_page_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    at: time::OffsetDateTime,
    deadline: &mut time::OffsetDateTime,
    page: ArtifactPage<'_>,
) -> Result<(Vec<(time::OffsetDateTime, Uuid, Value)>, bool), TaskFailure> {
    let rows = sqlx::query(
        "SELECT a.artifact_id, a.project_id, a.folder_id, a.created_by_principal_id,
                a.name, a.revision, a.created_at, cv.artifact_version_id
         FROM aw.artifacts a
         JOIN LATERAL (
             SELECT v.artifact_version_id
             FROM aw.artifact_versions v
             WHERE v.workspace_id = a.workspace_id
               AND v.artifact_id = a.artifact_id
               AND v.withdrawn_at IS NULL
             ORDER BY v.version DESC
             LIMIT 1
         ) cv ON true
         WHERE a.workspace_id = $1
           AND a.archived_at IS NULL
           AND (a.project_id = ANY($2) OR ($3 AND a.project_id IS NULL))
           AND ($4::uuid IS NULL OR EXISTS (
               SELECT 1
               FROM aw.task_artifacts ta
               JOIN aw.artifact_versions tav
                 ON tav.workspace_id = ta.workspace_id
                AND tav.artifact_version_id = ta.artifact_version_id
               WHERE ta.workspace_id = a.workspace_id
                 AND ta.task_id = $4
                 AND tav.artifact_id = a.artifact_id
                 AND tav.withdrawn_at IS NULL
           ) OR EXISTS (
               SELECT 1
               FROM aw.artifact_uploads au
               JOIN aw.artifact_versions uav
                 ON uav.workspace_id = au.workspace_id
                AND uav.upload_id = au.upload_id
               WHERE au.workspace_id = a.workspace_id
                 AND au.artifact_id = a.artifact_id
                 AND au.task_id = $4
                 AND au.state = 'published'
                 AND uav.withdrawn_at IS NULL
           ))
           AND ($5::timestamptz IS NULL
                OR a.created_at < $5
                OR (a.created_at = $5 AND a.artifact_id > $6))
         ORDER BY a.created_at DESC, a.artifact_id ASC
         LIMIT $7",
    )
    .bind(page.workspace)
    .bind(page.projects)
    .bind(page.include_workspace_level)
    .bind(page.task_id)
    .bind(page.after.map(|(created_at, _)| created_at))
    .bind(page.after.map(|(_, id)| id))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let limit = page.limit as usize;
    let has_more = rows.len() > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit));
    for row in rows.into_iter().take(limit) {
        let artifact = ArtifactTarget {
            id: row.try_get(0).map_err(task::unavailable)?,
            project_id: row.try_get(1).map_err(task::unavailable)?,
            folder_id: row.try_get(2).map_err(task::unavailable)?,
            created_by_principal_id: row.try_get(3).map_err(task::unavailable)?,
            name: row.try_get(4).map_err(task::unavailable)?,
            revision: row.try_get(5).map_err(task::unavailable)?,
        };
        let created_at: time::OffsetDateTime = row.try_get(6).map_err(task::unavailable)?;
        let current_version_id: Uuid = row.try_get(7).map_err(task::unavailable)?;
        let body = render_artifact(
            tx,
            access,
            page.workspace,
            &artifact,
            Some(current_version_id),
            at,
            deadline,
        )
        .await?;
        items.push((created_at, artifact.id, body));
    }
    Ok((items, has_more))
}

async fn render_artifact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    access: &task::Access,
    workspace_id: Uuid,
    artifact: &ArtifactTarget,
    current_version_id: Option<Uuid>,
    at: time::OffsetDateTime,
    deadline: &mut time::OffsetDateTime,
) -> Result<Value, TaskFailure> {
    let owner_row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, owner_principal_id
         FROM aw.principals
         WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(artifact.created_by_principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let owner = match owner_row {
        Some((kind, owner_id)) => {
            let mut actor = json!({
                "principal_id": artifact.created_by_principal_id.to_string(),
                "kind": kind,
            });
            if let Some(owner_id) = owner_id {
                actor["owner_id"] = json!(owner_id.to_string());
            }
            actor
        }
        None => Value::Null,
    };

    let visible_folder_id = if let Some(folder_id) = artifact.folder_id {
        let folder_row: Option<(Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT project_id, archived_at IS NOT NULL
             FROM aw.folders
             WHERE workspace_id = $1 AND folder_id = $2",
        )
        .bind(workspace_id)
        .bind(folder_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(task::unavailable)?;
        match folder_row {
            Some((folder_project_id, false)) if folder_project_id == artifact.project_id => {
                Some(folder_id)
            }
            Some((Some(folder_project_id), false)) => {
                let decision = task::disclosure::gate_project_visibility(
                    tx,
                    access,
                    workspace_id,
                    folder_project_id,
                    &[aw_domain::identity::Action::ArtifactsRead],
                    at,
                )
                .await?;
                if decision.gate == task::Gate::Allowed {
                    if let Some(expires) = decision.deadline {
                        *deadline = (*deadline).min(expires);
                    }
                    Some(folder_id)
                } else {
                    None
                }
            }
            Some((None, false)) => {
                if task::disclosure::evaluate_workspace_visibility(
                    access,
                    &[aw_domain::identity::Action::ArtifactsRead],
                ) == task::Gate::Allowed
                {
                    Some(folder_id)
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        None
    };

    let mut body = json!({
        "artifact_id": artifact.id.to_string(),
        "revision": artifact.revision.to_string(),
        "name": artifact.name,
        "status": "published",
        "owner": owner,
        "folder_id": visible_folder_id.map(|id| id.to_string()),
    });
    if let Some(version_id) = current_version_id {
        body["current_version_id"] = json!(version_id.to_string());
    }
    if let Some(project_id) = artifact.project_id {
        body["project_id"] = json!(project_id.to_string());
    }
    Ok(body)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn version_metadata(
    artifact_id: Uuid,
    version_id: Uuid,
    revision: i64,
    name: &str,
    media: &str,
    size: i64,
    sha: &str,
    published: time::OffsetDateTime,
    author: Value,
    withdrawn: Option<time::OffsetDateTime>,
) -> Value {
    let mut body = json!({
        "artifact_id": artifact_id.to_string(),
        "artifact_version_id": version_id.to_string(),
        "revision": revision.to_string(),
        "name": name,
        "media_type": media,
        "size_bytes": size.to_string(),
        "sha256": sha,
        "created_at": task::format_ts(published),
        "author": author,
    });
    if let Some(withdrawn) = withdrawn {
        body["tombstoned_at"] = json!(task::format_ts(withdrawn));
    }
    body
}

fn upload_body(
    upload_id: Uuid,
    expires: time::OffsetDateTime,
    status: &str,
    size: i64,
    sha: &str,
) -> Value {
    json!({
        "upload_id": upload_id.to_string(),
        "expires_at": task::format_ts(expires),
        "status": status,
        "expected_size_bytes": size.to_string(),
        "expected_sha256": sha,
    })
}

struct PresentedCredential {
    token_id: Option<Uuid>,
    user_id: Option<Uuid>,
    session_id: Option<Uuid>,
}

fn credential_of(access: &task::Access) -> Result<PresentedCredential, TaskFailure> {
    match access.class {
        ProofClass::WebSession => Ok(PresentedCredential {
            token_id: None,
            user_id: access.user_id,
            session_id: access.web_session_id,
        }),
        ProofClass::Bearer => Ok(PresentedCredential {
            token_id: access.token_id,
            user_id: None,
            session_id: None,
        }),
    }
}

fn store_failure(error: StoreError) -> TaskFailure {
    match error {
        StoreError::Rejected | StoreError::Unverified | StoreError::Failed(_) => {
            TaskFailure::Unavailable
        }
        StoreError::Mismatch => TaskFailure::Unprocessable("integrity_mismatch"),
        StoreError::Exists => TaskFailure::Conflict(TaskConflict::UploadState),
        StoreError::TooLarge => TaskFailure::PayloadTooLarge,
    }
}

/// The wire schema bounds only the length. A folder name never becomes a path,
/// and NUL is refused because PostgreSQL text cannot hold it.
fn checked_folder_name(value: &str) -> Result<&str, TaskFailure> {
    if !(1..=200).contains(&value.chars().count()) || value.contains('\0') {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(value)
}

fn checked_name(value: &str) -> Result<String, TaskFailure> {
    let count = value.chars().count();
    if count == 0
        || count > 255
        || value
            .chars()
            .any(|char| char.is_control() || matches!(char, '/' | '\\' | '\0'))
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(value.to_owned())
}

fn checked_media(value: &str) -> Result<String, TaskFailure> {
    if value.is_empty()
        || value.len() > 127
        || value
            .chars()
            .any(|char| char.is_control() || char.is_whitespace())
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(value.to_owned())
}

pub(crate) fn checked_reason(value: &str) -> Result<(), TaskFailure> {
    let count = value.chars().count();
    if count == 0 || count > 1000 || value.chars().any(char::is_control) {
        Err(TaskFailure::InvalidRequest)
    } else {
        Ok(())
    }
}

fn decode_sha(hex_text: &str) -> Result<Vec<u8>, TaskFailure> {
    if hex_text.len() != 64
        || !hex_text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(TaskFailure::InvalidRequest);
    }
    let mut out = Vec::with_capacity(32);
    let bytes = hex_text.as_bytes();
    let mut index = 0;
    while index < 64 {
        let hi = hex_value(bytes[index])?;
        let lo = hex_value(bytes[index + 1])?;
        out.push((hi << 4) | lo);
        index += 2;
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Result<u8, TaskFailure> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(TaskFailure::InvalidRequest),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
