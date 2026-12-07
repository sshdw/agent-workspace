//! Git link and external-operation ports. Authorization runs in the persistence transaction.

use std::future::Future;

use crate::task::{Proof, TaskFailure, TaskOutcome};

#[derive(Clone, Debug)]
pub struct EvidenceRef {
    pub kind: String,
    pub id: [u8; 16],
}

pub struct ReportGitLink {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub kind: String,
    pub repository_id: [u8; 16],
    pub summary: String,
    pub url: Option<String>,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub task_id: Option<[u8; 16]>,
    pub worktree_id: Option<[u8; 16]>,
    pub worktree_repository_id: Option<[u8; 16]>,
    pub worktree_branch: Option<String>,
    pub worktree_commit: Option<String>,
    pub dirty_paths: Vec<String>,
    pub evidence_id: Option<[u8; 16]>,
}

pub struct VerifyGitLink {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub git_link_id: [u8; 16],
    pub expected_revision: i64,
    pub outcome: String,
    pub reason: String,
    pub evidence: Vec<EvidenceRef>,
}

pub struct ReadGitLink {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub git_link_id: [u8; 16],
}

pub struct ListGitLinks {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub task_id: Option<[u8; 16]>,
    pub limit: i64,
}

pub struct RecordExternalIntent {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub action: String,
    pub repository_id: [u8; 16],
    pub reason: String,
    pub task_id: Option<[u8; 16]>,
    pub target_ref: Option<String>,
    pub confirmation_id: Option<[u8; 16]>,
}

pub struct MarkExternalSubmitted {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub external_operation_id: [u8; 16],
    pub expected_revision: i64,
}

pub struct ReconcileExternal {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub external_operation_id: [u8; 16],
    pub expected_revision: i64,
    pub outcome: String,
    pub reason: String,
    pub evidence: Vec<EvidenceRef>,
}

pub struct ReadExternal {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub external_operation_id: [u8; 16],
}

pub trait GitStore: Clone + Send + Sync + 'static {
    fn report_link(
        &self,
        command: ReportGitLink,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn verify_link(
        &self,
        command: VerifyGitLink,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn get_link(
        &self,
        command: ReadGitLink,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn list_links(
        &self,
        command: ListGitLinks,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn record_intent(
        &self,
        command: RecordExternalIntent,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn mark_submitted(
        &self,
        command: MarkExternalSubmitted,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn reconcile(
        &self,
        command: ReconcileExternal,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn get_operation(
        &self,
        command: ReadExternal,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
