//! Same-key mutation receipts. Persistence stores the row; this names the kinds.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationKind {
    CreateTask,
    ClaimTask,
    StartTask,
    PublishResult,
    ReplaceDependencies,
    AssignTask,
    HoldTask,
    ResumeTask,
    ReleaseLock,
    OverrideConflict,
    RenewLease,
    SaveCheckpoint,
    ReleaseLease,
}

impl OperationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CreateTask => "createTask",
            Self::ClaimTask => "claimTask",
            Self::StartTask => "startTask",
            Self::PublishResult => "publishTaskResult",
            Self::ReplaceDependencies => "replaceTaskDependencies",
            Self::AssignTask => "assignTask",
            Self::HoldTask => "holdTask",
            Self::ResumeTask => "resumeTaskScheduling",
            Self::ReleaseLock => "releaseTaskLock",
            Self::OverrideConflict => "overrideResourceConflict",
            Self::RenewLease => "renewTaskLease",
            Self::SaveCheckpoint => "saveTaskCheckpoint",
            Self::ReleaseLease => "releaseTaskLease",
        }
    }
}

/// Retained receipt window. A compacted or expired body is never re-executed.
pub const RECEIPT_DAYS: i64 = 7;
