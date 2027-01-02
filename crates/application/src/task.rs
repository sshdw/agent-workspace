//! Task command port. Authorization and fencing run inside the persistence transaction.

use std::future::Future;

use aw_domain::ownership::Ownership;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProofClass {
    WebSession,
    Bearer,
}

/// Presented credential material. Debug output never includes the secret.
pub struct Proof {
    pub class: ProofClass,
    pub hex: String,
}

impl std::fmt::Debug for Proof {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Proof([redacted])")
    }
}

#[derive(Clone, Debug)]
pub struct ReviewPolicy {
    pub require_review: bool,
    pub allowed_reviewer_kinds: Vec<String>,
    pub required_check_ids: Vec<String>,
    pub critical: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskConflict {
    Revision,
    ContextStale,
    Claim,
    StaleFence,
    SchedulingHeld,
    DependencyIncomplete,
    InvalidTransition,
    Idempotency,
    RecoveryBlocked,
    DependencyCycle,
    Resource,
    ScopeChanged,
    UploadState,
    Quota,
    ClaimQuota,
    ConflictingReport,
    ExternalUnknown,
    ReviewRequired,
    LastOwner,
}

impl TaskConflict {
    pub fn code(self) -> &'static str {
        match self {
            Self::Revision => "revision_conflict",
            Self::ContextStale => "context_stale",
            Self::Claim => "claim_conflict",
            Self::StaleFence => "stale_fence",
            Self::SchedulingHeld => "scheduling_held",
            Self::DependencyIncomplete => "dependency_incomplete",
            Self::InvalidTransition => "invalid_transition",
            Self::Idempotency => "idempotency_conflict",
            Self::RecoveryBlocked => "recovery_blocked",
            Self::DependencyCycle => "dependency_cycle",
            Self::Resource => "resource_conflict",
            Self::ScopeChanged => "scope_changed",
            Self::UploadState => "upload_state_conflict",
            Self::Quota | Self::ClaimQuota => "quota_blocked",
            Self::ConflictingReport => "revision_conflict",
            Self::ExternalUnknown => "external_outcome_unknown",
            Self::ReviewRequired => "review_required",
            Self::LastOwner => "last_owner",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Revision => "The task revision does not match.",
            Self::ContextStale => "The task context version does not match.",
            Self::Claim => "The task already has an exclusive owner.",
            Self::StaleFence => "This attempt no longer owns the task.",
            Self::SchedulingHeld => "Scheduling is held for this task.",
            Self::DependencyIncomplete => "The task still has unfinished dependencies.",
            Self::InvalidTransition => "The task state does not allow this transition.",
            Self::Idempotency => "The idempotency key belongs to a different request.",
            Self::RecoveryBlocked => "Recovery must finish before another claim.",
            Self::DependencyCycle => "The dependency graph would contain a cycle.",
            Self::Resource => "An exclusive resource lock conflicts with this request.",
            Self::ScopeChanged => "The page cursor no longer matches this authorization.",
            Self::UploadState => "The upload cannot accept this transition.",
            Self::Quota => "The workspace cannot accept another upload.",
            Self::ClaimQuota => "A confirmed fresh quota or budget block prevents this claim.",
            Self::ConflictingReport => {
                "A stored observation already uses this source id with different evidence."
            }
            Self::ExternalUnknown => {
                "An external effect is unknown and blocks another dispatch until reconcile."
            }
            Self::ReviewRequired => "The current result does not have the required review.",
            Self::LastOwner => "The workspace must keep at least one active owner.",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskFailure {
    Unavailable,
    InvalidRequest,
    Cursor,
    InvalidCredential,
    PermissionDenied,
    NotFound,
    Conflict(TaskConflict),
    Unprocessable(&'static str),
    Gone(&'static str),
    VersionUnsupported,
    Precondition(&'static str),
    PayloadTooLarge,
}

impl TaskFailure {
    pub fn status(self) -> u16 {
        match self {
            Self::Unavailable => 503,
            Self::InvalidRequest | Self::Cursor => 400,
            Self::InvalidCredential => 401,
            Self::PermissionDenied => 403,
            Self::NotFound => 404,
            Self::VersionUnsupported => 406,
            Self::Conflict(_) => 409,
            Self::Gone(_) => 410,
            Self::Precondition(_) => 412,
            Self::PayloadTooLarge => 413,
            Self::Unprocessable(_) => 422,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "service_unavailable",
            Self::InvalidRequest => "invalid_request",
            Self::Cursor => "cursor_invalid",
            Self::InvalidCredential => "invalid_credential",
            Self::PermissionDenied => "permission_denied",
            Self::NotFound => "not_found",
            Self::VersionUnsupported => "version_unsupported",
            Self::Conflict(conflict) => conflict.code(),
            Self::Gone(code) | Self::Precondition(code) | Self::Unprocessable(code) => code,
            Self::PayloadTooLarge => "payload_too_large",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "The task service is unavailable.",
            Self::InvalidRequest => "The request is malformed.",
            Self::Cursor => "The page cursor is invalid.",
            Self::InvalidCredential => "The presented credential is invalid.",
            Self::PermissionDenied => "The caller is not authorized for this operation.",
            Self::NotFound => "The requested resource was not found.",
            Self::VersionUnsupported => "The requested contract version is unavailable.",
            Self::Conflict(conflict) => conflict.message(),
            Self::Gone("idempotency_expired") => "The stored operation result has expired.",
            Self::Gone("cursor_expired") => "The event cursor is outside the retained prefix.",
            Self::Gone(_) => "The requested resource is no longer available.",
            Self::Precondition("precondition_required") => {
                "The request is missing a required precondition."
            }
            Self::Precondition(_) => "A required precondition is missing.",
            Self::Unprocessable("capability_unavailable") => {
                "The requested capability is not available."
            }
            Self::Unprocessable("invalid_reference") => "A referenced object is not valid.",
            Self::Unprocessable("integrity_mismatch") => {
                "The bytes do not match the declared digest."
            }
            Self::PayloadTooLarge => "The upload exceeds the configured limit.",
            Self::Unprocessable(_) => "The request cannot be processed.",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TaskOutcome {
    pub status: u16,
    pub body_json: String,
    pub replay: bool,
}

#[derive(Clone, Debug)]
pub struct CapabilityReport {
    pub name: String,
    pub status: &'static str,
    pub permitted: bool,
    pub reason: Option<&'static str>,
}

pub struct Negotiate {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub versions: Vec<String>,
    pub capabilities: Vec<String>,
}

pub struct CreateTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub project_id: [u8; 16],
    pub title: String,
    pub description: String,
    pub priority: i32,
    pub acceptance_criteria: Vec<String>,
    pub required_capabilities: Vec<String>,
    pub review_policy: Option<ReviewPolicy>,
    pub unsupported: bool,
}

/// The only protocol version the Hub selects when it opens an agent session.
pub const SESSION_VERSION: &str = "1.0";

/// Judge the contract versions a client offers in a `Negotiation`.
pub fn check_versions(versions: &[String]) -> Result<(), TaskFailure> {
    if versions.is_empty()
        || versions
            .iter()
            .any(|version| !version.starts_with("1.") || version.len() > 8)
    {
        return Err(TaskFailure::InvalidRequest);
    }
    if !versions.iter().any(|version| version == SESSION_VERSION) {
        return Err(TaskFailure::VersionUnsupported);
    }
    Ok(())
}

/// These reads share the same disclosure fence.
pub enum TaskCollection {
    Inbox,
    DeadLetters,
    Projects,
    Project {
        project_id: [u8; 16],
    },
    Repositories {
        project_id: [u8; 16],
    },
    ProjectGrants {
        project_id: [u8; 16],
    },
    ExternalOperations {
        project_id: Option<[u8; 16]>,
        task_id: Option<[u8; 16]>,
    },
    Agents {
        project_id: Option<[u8; 16]>,
    },
    Agent {
        agent_id: [u8; 16],
    },
    AgentChildren {
        agent_id: [u8; 16],
    },
    AgentSessions {
        agent_id: [u8; 16],
    },
    AgentSession {
        agent_id: [u8; 16],
        session_id: [u8; 16],
    },
    Tasks {
        project_id: Option<[u8; 16]>,
        status: Option<String>,
        agent_id: Option<[u8; 16]>,
        oldest: bool,
    },
    Checkpoints {
        task_id: [u8; 16],
    },
    Checkpoint {
        task_id: [u8; 16],
        checkpoint_id: [u8; 16],
    },
    ArtifactUpload {
        upload_id: [u8; 16],
    },
    Folders {
        project_id: Option<[u8; 16]>,
    },
    Groups,
    Integrations,
    Subscriptions,
    Messages {
        project_id: Option<[u8; 16]>,
        task_id: Option<[u8; 16]>,
        /// Exclusive upper and inclusive lower UTC bounds, as received.
        before: Option<String>,
        after: Option<String>,
        oldest: bool,
    },
    Message {
        message_id: [u8; 16],
    },
    Credentials,
    Artifacts {
        project_id: Option<[u8; 16]>,
        task_id: Option<[u8; 16]>,
    },
    Artifact {
        artifact_id: [u8; 16],
    },
    ArtifactVersions {
        artifact_id: [u8; 16],
    },
    Results {
        task_id: [u8; 16],
    },
    Reviews {
        task_id: [u8; 16],
    },
    Recoveries {
        task_id: [u8; 16],
    },
    Knowledge {
        project_id: Option<[u8; 16]>,
        kind: Option<String>,
        status: Option<String>,
        oldest: bool,
    },
    KnowledgeVersions {
        knowledge_id: [u8; 16],
    },
    /// Search authorized titles/content through the same finite-disclosure fence.
    Search {
        query: String,
        kind: Option<String>,
        project_id: Option<[u8; 16]>,
    },
}

pub struct ListTaskPage {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub target: TaskCollection,
    pub limit: i64,
    pub cursor: Option<String>,
    pub cursor_key: [u8; 32],
    pub incarnation: [u8; 16],
}

pub struct ReadTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub cursor: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ResourceDeclaration {
    pub repository_id: [u8; 16],
    pub kind: String,
    pub path: String,
    pub access: String,
    pub worktree_id: Option<[u8; 16]>,
    pub branch: Option<String>,
}

pub struct ClaimTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub session_id: Option<[u8; 16]>,
    pub resources: Vec<ResourceDeclaration>,
    pub override_id: Option<[u8; 16]>,
    pub recovery: bool,
}

pub struct ReplaceDependencies {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub predecessors: Vec<[u8; 16]>,
}

pub struct ListReady {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub agent_id: Option<[u8; 16]>,
    pub limit: i64,
    pub cursor: Option<String>,
}

pub struct AssignTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub assignee: Option<[u8; 16]>,
}

pub struct HoldTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
    pub disposition: String,
}

pub struct ResumeTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct ListConflicts {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub task_id: Option<[u8; 16]>,
    pub limit: i64,
    pub cursor: Option<String>,
}

pub struct ListTaskLocks {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub limit: i64,
    pub cursor: Option<String>,
}

pub struct AcquireTaskLocks {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub resources: Vec<ResourceDeclaration>,
    pub override_id: Option<[u8; 16]>,
}

pub struct ReleaseLock {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub lock_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
    pub ownership: Option<Ownership>,
}

pub struct OverrideConflict {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub conflict_id: [u8; 16],
    pub expected_revision: i64,
    pub task_id: [u8; 16],
    pub reason: String,
}

pub struct ReadLease {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub lease_id: [u8; 16],
}

pub struct StartTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub context_version: String,
}

/// `release` ends the attempt through recovery instead of keeping it blocked.
pub struct BlockTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub reason: String,
    pub release: bool,
}

pub struct UnblockTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub context_version: String,
    pub reason: Option<String>,
}

pub struct FailTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub reason: String,
    pub checkpoint_id: Option<[u8; 16]>,
}

/// Cancels, reopens or archives a task. None of them needs a fence.
pub struct TaskDecision {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

/// Edits versioned task metadata and policy within scope.
pub struct UpdateTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<i32>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub required_capabilities: Option<Vec<String>>,
    pub parent_task_id: Option<Option<[u8; 16]>>,
    pub review_policy: Option<ReviewPolicy>,
    pub ownership: Option<Ownership>,
    pub unsupported: bool,
}

/// Explicitly requeues a failed task or requests recovery.
pub struct RetryTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
    pub recovery_id: Option<[u8; 16]>,
}

pub struct PublishResult {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub summary: String,
    pub context_version: String,
    pub unsupported: bool,
}

pub struct CompleteTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub result_id: [u8; 16],
    pub context_version: String,
    pub ownership: Option<Ownership>,
    pub reason: Option<String>,
}

pub struct ReadResult {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub result_id: [u8; 16],
}

pub struct ReadOperation {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
}

pub struct RenewLease {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub lease_id: [u8; 16],
    pub expected_lease_revision: i64,
    pub ownership: Ownership,
}

pub struct SaveCheckpoint {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub completed: Vec<String>,
    pub current: String,
    pub remaining: Vec<String>,
    pub dirty_state: String,
    pub blocker: Option<String>,
    pub evidence_refs: bool,
}

pub struct ReleaseLease {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub lease_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub reason: String,
    pub checkpoint_id: Option<[u8; 16]>,
}

pub struct HandoffTask {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub expected_revision: i64,
    pub ownership: Ownership,
    pub checkpoint_id: [u8; 16],
    pub reason: String,
    pub recipient_principal_id: Option<[u8; 16]>,
}

pub struct ReadRecovery {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub recovery_id: [u8; 16],
}

#[derive(Clone, Debug)]
pub struct SalvageGit {
    pub repository_id: [u8; 16],
    pub worktree_id: Option<[u8; 16]>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub dirty_paths: Option<Vec<String>>,
    pub evidence_id: Option<[u8; 16]>,
}

pub struct ProposeSalvage {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub path_recovery_id: [u8; 16],
    pub body_recovery_id: [u8; 16],
    pub artifact_id: [u8; 16],
    pub artifact_version_id: [u8; 16],
    pub reason: String,
    pub git: Option<SalvageGit>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SalvageDecisionKind {
    Accepted,
    Rejected,
}

impl SalvageDecisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

pub struct DecideSalvage {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub recovery_id: [u8; 16],
    pub salvage_id: [u8; 16],
    pub expected_revision: i64,
    pub expected_recovery_revision: i64,
    pub decision: SalvageDecisionKind,
    pub reason: String,
}

pub struct ReconcileTaskRecovery {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub task_id: [u8; 16],
    pub recovery_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct EventSnapshot {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub cursor_key: [u8; 32],
}

pub struct EventPoll {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub cursor: Option<String>,
    pub last_event_id: Option<String>,
    pub cursor_key: [u8; 32],
}

/// Receipt, reading and processing are independent facts about one delivery. None
/// implies another. Processing names the event that the delivery requires.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxMark {
    Delivered,
    Read,
    Acknowledged { event_id: [u8; 16] },
}

pub struct MarkInbox {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub inbox_item_id: [u8; 16],
    pub expected_revision: i64,
    pub mark: InboxMark,
}

pub struct MessageReference {
    pub kind: String,
    pub id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub revision: Option<i64>,
}

pub struct MessageScope {
    pub kind: String,
    pub project_id: Option<[u8; 16]>,
    pub task_id: Option<[u8; 16]>,
    pub recipient_ids: Vec<[u8; 16]>,
    pub group_ids: Vec<[u8; 16]>,
}

pub struct SendMessage {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub scope: MessageScope,
    pub kind: String,
    pub body: String,
    pub reply_to_id: Option<[u8; 16]>,
    pub mentions: Vec<MessageReference>,
    pub related: Vec<MessageReference>,
}

/// `Selected` names the events by the listed targets and types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventScope {
    Selected,
    AllAuthorized,
}

impl EventScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::AllAuthorized => "all_authorized",
        }
    }
}

pub struct SubscriptionTarget {
    pub kind: String,
    pub id: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub revision: Option<i64>,
}

pub struct Subscribe {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub targets: Vec<SubscriptionTarget>,
    pub event_types: Vec<String>,
    pub event_scope: EventScope,
}

pub struct Unsubscribe {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub subscription_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub trait TaskStore: Clone + Send + Sync + 'static {
    /// A collection can only be handed off through its accompanying read fence.
    type PageDisclosure: Send;

    fn negotiate(
        &self,
        command: Negotiate,
    ) -> impl Future<Output = Result<(Vec<CapabilityReport>, String), TaskFailure>> + Send;

    fn create_task(
        &self,
        command: CreateTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn update_task(
        &self,
        command: UpdateTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn retry_task(
        &self,
        command: RetryTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn list_task_page(
        &self,
        command: ListTaskPage,
    ) -> impl Future<Output = Result<(String, Self::PageDisclosure), TaskFailure>> + Send;

    fn get_task(
        &self,
        command: ReadTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_context(
        &self,
        command: ReadTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn check_context(
        &self,
        command: crate::context::CheckContext,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn claim_task(
        &self,
        command: ClaimTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_lease(
        &self,
        command: ReadLease,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn start_task(
        &self,
        command: StartTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn publish_result(
        &self,
        command: PublishResult,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn complete_task(
        &self,
        command: CompleteTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_result(
        &self,
        command: ReadResult,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_operation(
        &self,
        command: ReadOperation,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn replace_dependencies(
        &self,
        command: ReplaceDependencies,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn list_ready(
        &self,
        command: ListReady,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn assign_task(
        &self,
        command: AssignTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn hold_task(
        &self,
        command: HoldTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn resume_task(
        &self,
        command: ResumeTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn list_conflicts(
        &self,
        command: ListConflicts,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn list_task_locks(
        &self,
        command: ListTaskLocks,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn acquire_task_locks(
        &self,
        command: AcquireTaskLocks,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn release_lock(
        &self,
        command: ReleaseLock,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn override_conflict(
        &self,
        command: OverrideConflict,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn renew_lease(
        &self,
        command: RenewLease,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn save_checkpoint(
        &self,
        command: SaveCheckpoint,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn release_lease(
        &self,
        command: ReleaseLease,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn handoff_task(
        &self,
        command: HandoffTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn block_task(
        &self,
        command: BlockTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn unblock_task(
        &self,
        command: UnblockTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn fail_task(
        &self,
        command: FailTask,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn cancel_task(
        &self,
        command: TaskDecision,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn reopen_task(
        &self,
        command: TaskDecision,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn archive_task(
        &self,
        command: TaskDecision,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_recovery(
        &self,
        command: ReadRecovery,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn propose_salvage(
        &self,
        command: ProposeSalvage,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn decide_salvage(
        &self,
        command: DecideSalvage,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn reconcile_task_recovery(
        &self,
        command: ReconcileTaskRecovery,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn event_snapshot(
        &self,
        command: EventSnapshot,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn poll_events(
        &self,
        command: EventPoll,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn subscribe(
        &self,
        command: Subscribe,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn unsubscribe(
        &self,
        command: Unsubscribe,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn mark_inbox(
        &self,
        command: MarkInbox,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn send_message(
        &self,
        command: SendMessage,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
