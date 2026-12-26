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
    RecoveryReconcile,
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
            Self::RecoveryReconcile => "recovery.reconcile",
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
}
