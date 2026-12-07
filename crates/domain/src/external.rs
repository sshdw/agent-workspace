//! External Git effects. Wire states are a projection of the stored ledger. No I/O.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredState {
    Pending,
    Dispatching,
    Acknowledged,
    Confirmed,
    Failed,
    Unknown,
}

impl StoredState {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "dispatching" => Some(Self::Dispatching),
            "acknowledged" => Some(Self::Acknowledged),
            "confirmed" => Some(Self::Confirmed),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Dispatching => "dispatching",
            Self::Acknowledged => "acknowledged",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireState {
    Intent,
    Submitted,
    Confirmed,
    Failed,
    Unknown,
}

impl WireState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::Submitted => "submitted",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// `pending` and `dispatching` project as `intent`. `acknowledged` projects as `submitted`.
pub fn project(state: StoredState) -> WireState {
    match state {
        StoredState::Pending | StoredState::Dispatching => WireState::Intent,
        StoredState::Acknowledged => WireState::Submitted,
        StoredState::Confirmed => WireState::Confirmed,
        StoredState::Failed => WireState::Failed,
        StoredState::Unknown => WireState::Unknown,
    }
}

pub fn lost_ack(state: StoredState) -> StoredState {
    match state {
        StoredState::Pending
        | StoredState::Dispatching
        | StoredState::Acknowledged
        | StoredState::Unknown => StoredState::Unknown,
        other => other,
    }
}

/// Unknown blocks another dispatch of that effect until reconcile.
pub fn dispatch_allowed(state: StoredState) -> bool {
    state != StoredState::Unknown
}

pub fn destructive(action: &str) -> bool {
    matches!(
        action,
        "merge" | "rebase" | "force_push" | "reset" | "delete_branch" | "deploy" | "revert"
    )
}

/// A task transition never authorizes an external effect.
pub fn task_transition_authorizes(_action: &str) -> bool {
    false
}

pub fn confirmation_present(confirmation_id: Option<&str>, target_ref: Option<&str>) -> bool {
    confirmation_id.is_some_and(|value| !value.is_empty())
        && target_ref.is_some_and(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_blocks_redispatch_and_lost_ack_is_unknown() {
        assert_eq!(project(StoredState::Pending), WireState::Intent);
        assert_eq!(project(StoredState::Dispatching), WireState::Intent);
        assert_eq!(project(StoredState::Acknowledged), WireState::Submitted);
        assert_eq!(lost_ack(StoredState::Acknowledged), StoredState::Unknown);
        assert!(!dispatch_allowed(StoredState::Unknown));
        assert!(dispatch_allowed(StoredState::Failed));
        assert!(dispatch_allowed(StoredState::Confirmed));
        assert!(destructive("rebase"));
        assert!(destructive("merge"));
        assert!(!destructive("create_branch"));
        assert!(!task_transition_authorizes("merge"));
        assert!(!task_transition_authorizes("force_push"));
        assert!(!confirmation_present(None, Some("refs/heads/main")));
        assert!(confirmation_present(Some("id"), Some("refs/heads/main")));
    }
}
