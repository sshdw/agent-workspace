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
    CreateKnowledge,
    ReviseKnowledge,
    PromoteKnowledge,
    ApproveKnowledge,
    RejectKnowledge,
    SupersedeKnowledge,
    CreateArtifactUpload,
    StageArtifactBytes,
    PublishArtifact,
    TombstoneArtifact,
    CreateQuotaPool,
    UpdateQuotaPool,
    SetQuotaPoolMembers,
    ReportQuotaObservation,
    CreateBudget,
    UpdateBudget,
    CreateQuotaAlertRule,
    UpdateQuotaAlertRule,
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
            Self::CreateKnowledge => "createKnowledge",
            Self::ReviseKnowledge => "reviseKnowledge",
            Self::PromoteKnowledge => "promoteKnowledge",
            Self::ApproveKnowledge => "approveKnowledge",
            Self::RejectKnowledge => "rejectKnowledge",
            Self::SupersedeKnowledge => "supersedeKnowledge",
            Self::CreateArtifactUpload => "createArtifactUpload",
            Self::StageArtifactBytes => "stageArtifactBytes",
            Self::PublishArtifact => "publishArtifact",
            Self::TombstoneArtifact => "tombstoneArtifactVersion",
            Self::CreateQuotaPool => "createQuotaPool",
            Self::UpdateQuotaPool => "updateQuotaPool",
            Self::SetQuotaPoolMembers => "setQuotaPoolMembers",
            Self::ReportQuotaObservation => "reportQuotaObservation",
            Self::CreateBudget => "createBudget",
            Self::UpdateBudget => "updateBudget",
            Self::CreateQuotaAlertRule => "createQuotaAlertRule",
            Self::UpdateQuotaAlertRule => "updateQuotaAlertRule",
        }
    }
}

/// Retained receipt window. A compacted or expired body is never re-executed.
pub const RECEIPT_DAYS: i64 = 7;
