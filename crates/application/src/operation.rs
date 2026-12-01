//! Same-key mutation receipts. Persistence stores the row; this names the kinds.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationKind {
    CreateTask,
    ClaimTask,
    StartTask,
    PublishResult,
}

impl OperationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CreateTask => "createTask",
            Self::ClaimTask => "claimTask",
            Self::StartTask => "startTask",
            Self::PublishResult => "publishTaskResult",
        }
    }
}

/// Retained receipt window. A compacted or expired body is never re-executed.
pub const RECEIPT_DAYS: i64 = 7;
