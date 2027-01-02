//! Workspace membership and last-owner rules.

use crate::identity::Action;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Role {
    Viewer,
    Member,
    Admin,
    Owner,
}

impl Role {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "viewer" => Some(Self::Viewer),
            "member" => Some(Self::Member),
            "admin" => Some(Self::Admin),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    pub fn allows(self, action: Action) -> bool {
        match action {
            Action::SessionSelf | Action::WorkspaceCreate => false,
            Action::WorkspaceRead | Action::ProjectsRead | Action::AgentsRead => true,
            Action::AgentsRegister
            | Action::AgentsSpawn
            | Action::AgentsSession
            | Action::AgentsControl => matches!(self, Self::Owner | Self::Admin | Self::Member),
            Action::ProjectsManage => matches!(self, Self::Owner | Self::Admin),
            Action::MembersManage | Action::WorkspaceManage => self == Self::Owner,
            Action::CredentialsManage => matches!(self, Self::Owner | Self::Admin | Self::Member),
            Action::TasksRead
            | Action::OperationsRead
            | Action::ResourcesRead
            | Action::RecoveryRead
            | Action::EventsRead
            | Action::InboxRead
            | Action::InboxAck
            | Action::MessagesRead
            | Action::SubscriptionsManage
            | Action::KnowledgeRead
            | Action::ArtifactsRead
            | Action::QuotaRead
            | Action::GitRead => true,
            Action::TasksCreate
            | Action::TasksUpdate
            | Action::TasksAssign
            | Action::TasksArchive
            | Action::TasksClaim
            | Action::TasksRenew
            | Action::TasksCheckpoint
            | Action::TasksHandoff
            | Action::TasksResult
            | Action::ResourcesDeclare
            | Action::KnowledgePublish
            | Action::ArtifactsWrite
            | Action::QuotaReport
            | Action::GitReport
            | Action::GitManage
            | Action::TasksReview
            | Action::TasksApprove
            | Action::RecoverySalvage
            | Action::RecoveryReconcile
            | Action::MessagesWrite => {
                matches!(self, Self::Owner | Self::Admin | Self::Member)
            }
            Action::TasksPause
            | Action::TasksCancel
            | Action::ResourcesOverride
            | Action::KnowledgeApprove
            | Action::ArtifactsDelete
            | Action::QuotaManage
            | Action::AuditRead => {
                matches!(self, Self::Owner | Self::Admin)
            }
        }
    }

    pub fn can_assign(self, target: Self) -> bool {
        match self {
            Self::Owner => true,
            Self::Admin => matches!(target, Self::Member | Self::Viewer),
            Self::Member | Self::Viewer => false,
        }
    }

    /// Checked when an invitation is issued and again when it is accepted.
    pub fn may_invite(self, target: Self) -> bool {
        self.allows(Action::MembersManage) && self.can_assign(target)
    }

    /// Whether an actor who already manages the project may issue or revoke this
    /// grant on it. Only an owner designates project managers and changes the
    /// grants of owners and admins. `beneficiary` is `None` for a principal
    /// without an active membership, such as an agent.
    pub fn may_delegate(self, beneficiary: Option<Self>, scopes: &[String]) -> bool {
        match self {
            Self::Owner => true,
            Self::Admin => {
                !matches!(beneficiary, Some(Self::Owner | Self::Admin))
                    && !scopes
                        .iter()
                        .any(|scope| scope == Action::ProjectsManage.scope())
            }
            Self::Member | Self::Viewer => false,
        }
    }
}

/// Removing or demoting this owner would leave the workspace without an active owner.
pub fn last_owner_protected(
    active_owners: u32,
    target_is_active_owner: bool,
    next: Option<Role>,
) -> bool {
    if !target_is_active_owner || active_owners > 1 {
        return false;
    }
    !matches!(next, Some(Role::Owner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_owner_cannot_leave_or_demote() {
        assert!(last_owner_protected(1, true, None));
        assert!(last_owner_protected(1, true, Some(Role::Admin)));
        assert!(!last_owner_protected(1, true, Some(Role::Owner)));
        assert!(!last_owner_protected(2, true, None));
        assert!(!last_owner_protected(1, false, None));
    }

    #[test]
    fn admin_cannot_invite_owners() {
        assert!(Role::Owner.can_assign(Role::Owner));
        assert!(!Role::Admin.can_assign(Role::Owner));
        assert!(Role::Admin.can_assign(Role::Member));
        assert!(!Role::Member.allows(Action::MembersManage));
        assert!(Role::Owner.allows(Action::MembersManage));
        assert!(Role::Owner.may_invite(Role::Owner));
        assert!(!Role::Admin.may_invite(Role::Viewer));
        assert!(!Role::Member.may_invite(Role::Viewer));
    }

    #[test]
    fn only_an_owner_designates_or_touches_managers() {
        let read = ["projects.read".to_owned()];
        let manage = ["projects.read".to_owned(), "projects.manage".to_owned()];
        assert!(Role::Owner.may_delegate(Some(Role::Owner), &manage));
        for beneficiary in [None, Some(Role::Viewer), Some(Role::Member)] {
            assert!(Role::Admin.may_delegate(beneficiary, &read));
            assert!(!Role::Admin.may_delegate(beneficiary, &manage));
            assert!(!Role::Member.may_delegate(beneficiary, &read));
        }
        assert!(!Role::Admin.may_delegate(Some(Role::Admin), &read));
        assert!(!Role::Admin.may_delegate(Some(Role::Owner), &read));
    }

    #[test]
    fn audit_read_is_allowed_only_for_owner_and_admin_roles() {
        assert!(Role::Owner.allows(Action::AuditRead));
        assert!(Role::Admin.allows(Action::AuditRead));
        assert!(!Role::Member.allows(Action::AuditRead));
        assert!(!Role::Viewer.allows(Action::AuditRead));
    }
}
