//! Knowledge command port. Authorization runs inside the persistence transaction.

use std::future::Future;

use crate::task::{Proof, TaskFailure, TaskOutcome};

pub struct KnowledgeText {
    pub title: String,
    pub reason: String,
    pub body: Option<String>,
    pub sources: Vec<String>,
}

pub struct ObjectRef {
    pub kind: String,
    pub id: [u8; 16],
}

pub struct CreateKnowledge {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub kind: String,
    pub text: KnowledgeText,
    pub artifact_version_id: Option<[u8; 16]>,
    pub related: Vec<ObjectRef>,
}

pub struct ReviseKnowledge {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub knowledge_id: [u8; 16],
    pub expected_revision: i64,
    pub text: Option<KnowledgeText>,
    pub artifact_version_id: Option<[u8; 16]>,
}

pub struct KnowledgeTransition {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub knowledge_id: [u8; 16],
    pub knowledge_version_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct SupersedeKnowledge {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub knowledge_id: [u8; 16],
    pub knowledge_version_id: [u8; 16],
    pub expected_revision: i64,
    pub replacement_knowledge_id: [u8; 16],
    pub replacement_version_id: [u8; 16],
    pub expected_replacement_revision: i64,
    pub reason: String,
}

pub struct ReadKnowledge {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub knowledge_id: [u8; 16],
    pub knowledge_version_id: Option<[u8; 16]>,
}

pub struct SearchKnowledge {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub query: String,
    pub kind: Option<String>,
    pub project_id: Option<[u8; 16]>,
}

pub trait KnowledgeStore: Clone + Send + Sync + 'static {
    fn create_knowledge(
        &self,
        command: CreateKnowledge,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn revise_knowledge(
        &self,
        command: ReviseKnowledge,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn promote_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn approve_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn reject_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn supersede_knowledge(
        &self,
        command: SupersedeKnowledge,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn read_knowledge(
        &self,
        command: ReadKnowledge,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn search(
        &self,
        command: SearchKnowledge,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
