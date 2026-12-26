//! Artifact command port. Bytes stay outside the database until publication checks pass.

use std::future::Future;

use crate::task::{Proof, TaskFailure, TaskOutcome};

pub struct ArtifactOwnership {
    pub attempt_id: [u8; 16],
    pub lease_id: [u8; 16],
    pub generation: i64,
}

pub struct CreateFolder {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    pub project_id: Option<[u8; 16]>,
    pub parent_folder_id: Option<[u8; 16]>,
}

pub struct UpdateFolder {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub folder_id: [u8; 16],
    pub expected_revision: i64,
    pub name: Option<String>,
    /// `None` keeps the parent. `Some(None)` moves the folder to the root of its scope.
    pub parent_folder_id: Option<Option<[u8; 16]>>,
}

pub struct ArchiveFolder {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub folder_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct UpdateArtifact {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub artifact_id: [u8; 16],
    pub expected_revision: i64,
    pub name: Option<String>,
    /// `None` keeps the folder. `Some(None)` takes the artifact out of its folder.
    pub folder_id: Option<Option<[u8; 16]>>,
}

pub struct ArchiveArtifact {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub artifact_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct CreateUpload {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    pub media_type: String,
    pub size_bytes: i64,
    pub sha256_hex: String,
    pub project_id: Option<[u8; 16]>,
    pub artifact_id: Option<[u8; 16]>,
    pub expected_artifact_revision: Option<i64>,
    pub folder_id: Option<[u8; 16]>,
    pub task_id: Option<[u8; 16]>,
    pub expected_task_revision: Option<i64>,
    pub ownership: Option<ArtifactOwnership>,
}

pub struct StageBytes {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub upload_id: [u8; 16],
    pub bytes: Vec<u8>,
}

pub struct PublishUpload {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub upload_id: [u8; 16],
    pub expected_artifact_revision: Option<i64>,
    pub ownership: Option<ArtifactOwnership>,
    pub expected_task_revision: Option<i64>,
}

pub struct AbortUpload {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub upload_id: [u8; 16],
    pub reason: String,
}

pub struct ReadArtifact {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub artifact_id: [u8; 16],
    pub artifact_version_id: [u8; 16],
}

pub struct TombstoneVersion {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub artifact_id: [u8; 16],
    pub artifact_version_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct Download {
    pub bytes: Vec<u8>,
}

pub trait ArtifactStore: Clone + Send + Sync + 'static {
    fn create_folder(
        &self,
        command: CreateFolder,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn update_folder(
        &self,
        command: UpdateFolder,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn archive_folder(
        &self,
        command: ArchiveFolder,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn update_artifact(
        &self,
        command: UpdateArtifact,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn archive_artifact(
        &self,
        command: ArchiveArtifact,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn create_upload(
        &self,
        command: CreateUpload,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn stage_bytes(
        &self,
        command: StageBytes,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn publish(
        &self,
        command: PublishUpload,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn abort_upload(
        &self,
        command: AbortUpload,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn read_version(
        &self,
        command: ReadArtifact,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn download(
        &self,
        command: ReadArtifact,
    ) -> impl Future<Output = Result<Download, TaskFailure>> + Send;

    fn tombstone(
        &self,
        command: TombstoneVersion,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
