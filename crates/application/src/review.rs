//! Review command port. The reviewer kind comes from the authenticated principal.

use std::future::Future;

use aw_domain::ownership::Ownership;

use crate::git::EvidenceRef;
use crate::task::{Proof, TaskFailure, TaskOutcome};

pub struct RequestReview {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub result_id: [u8; 16],
    pub context_version: String,
    pub ownership: Option<Ownership>,
    pub criteria_ids: Vec<String>,
}

pub struct SubmitReview {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub review_id: [u8; 16],
    pub expected_revision: i64,
    pub expected_task_revision: i64,
    pub result_id: [u8; 16],
    pub verdict: String,
    pub findings: String,
    pub evidence: Vec<ReviewEvidence>,
}

pub struct ReviewEvidence {
    pub check_id: String,
    pub status: String,
    pub link: Option<EvidenceRef>,
}

pub trait ReviewStore: Clone + Send + Sync + 'static {
    fn request_review(
        &self,
        command: RequestReview,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
    fn submit_review(
        &self,
        command: SubmitReview,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
