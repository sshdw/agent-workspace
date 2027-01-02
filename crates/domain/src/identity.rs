//! Account, session and credential values. No I/O.

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrincipalKind {
    Human,
    Agent,
    Service,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    SessionSelf,
    WorkspaceCreate,
    WorkspaceRead,
    WorkspaceManage,
    MembersManage,
    CredentialsManage,
    ProjectsRead,
    ProjectsManage,
    AgentsRead,
    AgentsRegister,
    AgentsSpawn,
    AgentsSession,
    AgentsControl,
    TasksRead,
    TasksCreate,
    TasksUpdate,
    TasksAssign,
    TasksClaim,
    TasksRenew,
    TasksCheckpoint,
    TasksHandoff,
    TasksResult,
    TasksPause,
    TasksCancel,
    TasksArchive,
    RecoveryRead,
    EventsRead,
    InboxRead,
    InboxAck,
    MessagesRead,
    MessagesWrite,
    SubscriptionsManage,
    ResourcesRead,
    ResourcesDeclare,
    ResourcesOverride,
    OperationsRead,
    KnowledgeRead,
    KnowledgePublish,
    KnowledgeApprove,
    ArtifactsRead,
    ArtifactsWrite,
    ArtifactsDelete,
    QuotaRead,
    QuotaReport,
    QuotaManage,
    GitRead,
    GitReport,
    GitManage,
    TasksReview,
    TasksApprove,
    RecoverySalvage,
    RecoveryReconcile,
    AuditRead,
}

impl Action {
    /// Stable permission token. Bearer ceilings and project grants use this spelling.
    pub fn scope(self) -> &'static str {
        match self {
            Self::SessionSelf => "session.self",
            Self::WorkspaceCreate => "workspace.create",
            Self::WorkspaceRead => "workspace.read",
            Self::WorkspaceManage => "workspace.manage",
            Self::MembersManage => "members.manage",
            Self::CredentialsManage => "credentials.manage",
            Self::ProjectsRead => "projects.read",
            Self::ProjectsManage => "projects.manage",
            Self::AgentsRead => "agents.read",
            Self::AgentsRegister => "agents.register",
            Self::AgentsSpawn => "agents.spawn",
            Self::AgentsSession => "agents.session",
            Self::AgentsControl => "agents.control",
            Self::TasksRead => "tasks.read",
            Self::TasksCreate => "tasks.create",
            Self::TasksUpdate => "tasks.update",
            Self::TasksAssign => "tasks.assign",
            Self::TasksClaim => "tasks.claim",
            Self::TasksRenew => "tasks.renew",
            Self::TasksCheckpoint => "tasks.checkpoint",
            Self::TasksHandoff => "tasks.handoff",
            Self::TasksResult => "tasks.result",
            Self::RecoveryRead => "recovery.read",
            Self::EventsRead => "events.read",
            Self::InboxRead => "inbox.read",
            Self::InboxAck => "inbox.ack",
            Self::MessagesRead => "messages.read",
            Self::MessagesWrite => "messages.write",
            Self::SubscriptionsManage => "subscriptions.manage",
            Self::TasksPause => "tasks.pause",
            Self::TasksCancel => "tasks.cancel",
            Self::TasksArchive => "tasks.archive",
            Self::ResourcesRead => "resources.read",
            Self::ResourcesDeclare => "resources.declare",
            Self::ResourcesOverride => "resources.override",
            Self::OperationsRead => "operations.read",
            Self::KnowledgeRead => "knowledge.read",
            Self::KnowledgePublish => "knowledge.publish",
            Self::KnowledgeApprove => "knowledge.approve",
            Self::ArtifactsRead => "artifacts.read",
            Self::ArtifactsWrite => "artifacts.write",
            Self::ArtifactsDelete => "artifacts.delete",
            Self::QuotaRead => "quota.read",
            Self::QuotaReport => "quota.report",
            Self::QuotaManage => "quota.manage",
            Self::GitRead => "git.read",
            Self::GitReport => "git.report",
            Self::GitManage => "git.manage",
            Self::TasksReview => "tasks.review",
            Self::TasksApprove => "tasks.approve",
            Self::RecoverySalvage => "recovery.salvage",
            Self::RecoveryReconcile => "recovery.reconcile",
            Self::AuditRead => "audit.read",
        }
    }

    /// Resolve a canonical permission scope string back to its domain [`Action`].
    pub fn from_scope(scope: &str) -> Option<Self> {
        match scope {
            "session.self" => Some(Self::SessionSelf),
            "workspace.create" => Some(Self::WorkspaceCreate),
            "workspace.read" => Some(Self::WorkspaceRead),
            "workspace.manage" => Some(Self::WorkspaceManage),
            "members.manage" => Some(Self::MembersManage),
            "credentials.manage" => Some(Self::CredentialsManage),
            "projects.read" => Some(Self::ProjectsRead),
            "projects.manage" => Some(Self::ProjectsManage),
            "agents.read" => Some(Self::AgentsRead),
            "agents.register" => Some(Self::AgentsRegister),
            "agents.spawn" => Some(Self::AgentsSpawn),
            "agents.session" => Some(Self::AgentsSession),
            "agents.control" => Some(Self::AgentsControl),
            "tasks.read" => Some(Self::TasksRead),
            "tasks.create" => Some(Self::TasksCreate),
            "tasks.update" => Some(Self::TasksUpdate),
            "tasks.assign" => Some(Self::TasksAssign),
            "tasks.claim" => Some(Self::TasksClaim),
            "tasks.renew" => Some(Self::TasksRenew),
            "tasks.checkpoint" => Some(Self::TasksCheckpoint),
            "tasks.handoff" => Some(Self::TasksHandoff),
            "tasks.result" => Some(Self::TasksResult),
            "tasks.pause" => Some(Self::TasksPause),
            "tasks.cancel" => Some(Self::TasksCancel),
            "tasks.archive" => Some(Self::TasksArchive),
            "recovery.read" => Some(Self::RecoveryRead),
            "events.read" => Some(Self::EventsRead),
            "inbox.read" => Some(Self::InboxRead),
            "inbox.ack" => Some(Self::InboxAck),
            "messages.read" => Some(Self::MessagesRead),
            "messages.write" => Some(Self::MessagesWrite),
            "subscriptions.manage" => Some(Self::SubscriptionsManage),
            "resources.read" => Some(Self::ResourcesRead),
            "resources.declare" => Some(Self::ResourcesDeclare),
            "resources.override" => Some(Self::ResourcesOverride),
            "operations.read" => Some(Self::OperationsRead),
            "knowledge.read" => Some(Self::KnowledgeRead),
            "knowledge.publish" => Some(Self::KnowledgePublish),
            "knowledge.approve" => Some(Self::KnowledgeApprove),
            "artifacts.read" => Some(Self::ArtifactsRead),
            "artifacts.write" => Some(Self::ArtifactsWrite),
            "artifacts.delete" => Some(Self::ArtifactsDelete),
            "quota.read" => Some(Self::QuotaRead),
            "quota.report" => Some(Self::QuotaReport),
            "quota.manage" => Some(Self::QuotaManage),
            "git.read" => Some(Self::GitRead),
            "git.report" => Some(Self::GitReport),
            "git.manage" => Some(Self::GitManage),
            "tasks.review" => Some(Self::TasksReview),
            "tasks.approve" => Some(Self::TasksApprove),
            "recovery.salvage" => Some(Self::RecoverySalvage),
            "recovery.reconcile" => Some(Self::RecoveryReconcile),
            "audit.read" => Some(Self::AuditRead),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialClass {
    WebSession,
    Bearer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrincipalId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionId(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TokenId(pub [u8; 16]);

const LOGIN_KEY_MAX: usize = 254;
const DISPLAY_NAME_MAX: usize = 200;
const WORKSPACE_NAME_MAX: usize = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityValidation {
    InvalidLoginKey,
    InvalidDisplayName,
    InvalidName,
}

pub fn login_key(value: &str) -> Result<String, IdentityValidation> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > LOGIN_KEY_MAX
        || trimmed.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
    {
        return Err(IdentityValidation::InvalidLoginKey);
    }
    Ok(trimmed.to_ascii_lowercase())
}

pub fn display_name(value: &str) -> Result<&str, IdentityValidation> {
    bounded_name(value, IdentityValidation::InvalidDisplayName)
}

pub fn workspace_name(value: &str) -> Result<&str, IdentityValidation> {
    bounded_name(value, IdentityValidation::InvalidName)
}

pub fn group_name(value: &str) -> Result<&str, IdentityValidation> {
    bounded_name(value, IdentityValidation::InvalidName)
}

pub fn service_name(value: &str) -> Result<&str, IdentityValidation> {
    bounded_name(value, IdentityValidation::InvalidName)
}

fn bounded_name(value: &str, error: IdentityValidation) -> Result<&str, IdentityValidation> {
    let len = value.chars().count();
    if value.is_empty()
        || len > DISPLAY_NAME_MAX
        || value.contains('\0')
        || value.len() > WORKSPACE_NAME_MAX * 4
    {
        Err(error)
    } else {
        Ok(value)
    }
}

impl fmt::Display for PrincipalKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Service => "service",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_key_is_normalized_and_bounded() {
        assert_eq!(
            login_key("Owner@Example.TEST").unwrap(),
            "owner@example.test"
        );
        assert!(login_key("").is_err());
        assert!(login_key("a".repeat(255).as_str()).is_err());
    }

    #[test]
    fn action_scope_round_trips() {
        let all = [
            Action::SessionSelf,
            Action::WorkspaceCreate,
            Action::WorkspaceRead,
            Action::WorkspaceManage,
            Action::MembersManage,
            Action::CredentialsManage,
            Action::ProjectsRead,
            Action::ProjectsManage,
            Action::AgentsRead,
            Action::AgentsRegister,
            Action::AgentsSpawn,
            Action::AgentsSession,
            Action::AgentsControl,
            Action::TasksRead,
            Action::TasksCreate,
            Action::TasksUpdate,
            Action::TasksAssign,
            Action::TasksClaim,
            Action::TasksRenew,
            Action::TasksCheckpoint,
            Action::TasksHandoff,
            Action::TasksResult,
            Action::TasksPause,
            Action::TasksCancel,
            Action::TasksArchive,
            Action::RecoveryRead,
            Action::EventsRead,
            Action::InboxRead,
            Action::InboxAck,
            Action::MessagesRead,
            Action::MessagesWrite,
            Action::SubscriptionsManage,
            Action::ResourcesRead,
            Action::ResourcesDeclare,
            Action::ResourcesOverride,
            Action::OperationsRead,
            Action::KnowledgeRead,
            Action::KnowledgePublish,
            Action::KnowledgeApprove,
            Action::ArtifactsRead,
            Action::ArtifactsWrite,
            Action::ArtifactsDelete,
            Action::QuotaRead,
            Action::QuotaReport,
            Action::QuotaManage,
            Action::GitRead,
            Action::GitReport,
            Action::GitManage,
            Action::TasksReview,
            Action::TasksApprove,
            Action::RecoverySalvage,
            Action::RecoveryReconcile,
            Action::AuditRead,
        ];
        for action in all {
            assert_eq!(Action::from_scope(action.scope()), Some(action));
        }
        assert_eq!(Action::from_scope("unknown.scope"), None);
        assert_eq!(service_name("ci-bot"), Ok("ci-bot"));
        assert!(service_name("").is_err());
        assert!(service_name("a".repeat(201).as_str()).is_err());
        assert!(service_name("bad\0name").is_err());
    }
}
