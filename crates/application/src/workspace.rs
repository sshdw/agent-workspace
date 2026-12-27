//! Workspace, membership, invitation, project and credential commands.

use std::future::Future;

use crate::{
    identity::{IdentityError, WorkspaceRow},
    task::{Proof, TaskFailure, TaskOutcome},
};

#[derive(Debug)]
pub struct CreateWorkspace {
    pub proof: Proof,
    /// Scoped to the account: no workspace exists yet.
    pub operation_id: [u8; 16],
    pub name: String,
}

pub struct CreateGroup {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    /// A set: the order carries no meaning.
    pub member_principal_ids: Vec<[u8; 16]>,
}

pub struct UpdateGroup {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub group_id: [u8; 16],
    pub expected_revision: i64,
    pub name: Option<String>,
    /// `None` keeps the members. `Some` is the whole new set, in any order.
    pub member_principal_ids: Option<Vec<[u8; 16]>>,
}

pub struct ArchiveGroup {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub group_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct CreateServicePrincipal {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub name: String,
    pub scopes: Vec<String>,
}

pub struct RevokeServicePrincipal {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub struct UpdateProject {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub project_id: [u8; 16],
    pub expected_revision: i64,
    pub name: Option<String>,
    pub description: Option<String>,
    pub review_policy: Option<crate::task::ReviewPolicy>,
    pub visibility: Option<String>,
    pub allow_cross_project_dependencies: Option<bool>,
}

pub struct ConnectRepository {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub project_id: [u8; 16],
    pub name: String,
    pub remote_url: Option<String>,
}

pub struct UpdateMember {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub membership_id: [u8; 16],
    pub expected_revision: i64,
    pub role: String,
    pub reason: Option<String>,
}

pub struct ArchiveRepository {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub project_id: [u8; 16],
    pub repository_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct InvitationIssued {
    pub invitation_id: [u8; 16],
    pub role: String,
    pub expires_at: String,
    pub invite_secret: String,
}

#[derive(Clone, Debug)]
pub struct IssuedCredential {
    pub credential_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub expires_at: String,
    pub scopes: Vec<String>,
    pub token: String,
}

/// Mutations take the caller's proof. The adapter checks it, and the authority the
/// caller holds, under the locks that precede the write; the request may have waited.
pub trait WorkspaceStore: Clone + Send + Sync + 'static {
    fn create_workspace(
        &self,
        command: CreateWorkspace,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// The receipt of the caller's own `create_workspace`, by its operation ID.
    fn workspace_creation(
        &self,
        proof: Proof,
        operation_id: [u8; 16],
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn get_workspace(
        &self,
        workspace_id: [u8; 16],
    ) -> impl Future<Output = Result<WorkspaceRow, IdentityError>> + Send;

    fn list_workspaces(
        &self,
        user_id: [u8; 16],
    ) -> impl Future<Output = Result<Vec<WorkspaceRow>, IdentityError>> + Send;

    fn patch_workspace(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        expected_revision: i64,
        name: String,
    ) -> impl Future<Output = Result<WorkspaceRow, IdentityError>> + Send;

    fn list_members(
        &self,
        workspace_id: [u8; 16],
    ) -> impl Future<Output = Result<Vec<MemberRow>, IdentityError>> + Send;

    fn revoke_member(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        membership_id: [u8; 16],
        expected_revision: i64,
    ) -> impl Future<Output = Result<MemberRow, IdentityError>> + Send;

    /// Change a member role. Requires a current human with `members.manage`.
    /// Demoting the last active owner is `last_owner`.
    fn update_member(
        &self,
        command: UpdateMember,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn create_invitation(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        email: String,
        role: String,
    ) -> impl Future<Output = Result<InvitationIssued, IdentityError>> + Send;

    fn list_invitations(
        &self,
        workspace_id: [u8; 16],
    ) -> impl Future<Output = Result<Vec<InvitationRow>, IdentityError>> + Send;

    fn revoke_invitation(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        invitation_id: [u8; 16],
    ) -> impl Future<Output = Result<InvitationRow, IdentityError>> + Send;

    /// Requires a current workspace owner. A member is a current human member, an
    /// enabled service, or a live agent that `getAgent` would show the caller.
    fn create_group(
        &self,
        command: CreateGroup,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Same authority as `create_group`, whose member rule applies to the members that
    /// the new set adds. A current member that is named again stays without that check.
    fn update_group(
        &self,
        command: UpdateGroup,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Same authority as `create_group`. The group keeps its members and its messages,
    /// but no longer routes one to the other.
    fn archive_group(
        &self,
        command: ArchiveGroup,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Create an explicitly scoped service identity. Requires a current workspace
    /// owner on a web session and scopes within the v1 service ceiling.
    fn create_service_principal(
        &self,
        command: CreateServicePrincipal,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Revoke a service principal and dependent active tokens, grants, and
    /// subscriptions. Requires a current workspace owner on a web session.
    fn revoke_service_principal(
        &self,
        command: RevokeServicePrincipal,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Change a project's public fields. Requires a current owner, or an admin
    /// holding their own live, direct `projects.manage` grant on this project.
    fn update_project(
        &self,
        command: UpdateProject,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Link a repository to a project without cloning it on the Hub. Same
    /// authority as `update_project`. A matching `remote_url` reuses the
    /// workspace repository row.
    fn connect_repository(
        &self,
        command: ConnectRepository,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Archive the project-repository link and retain history. Same authority
    /// as `update_project`. The shared repository row stays active.
    fn archive_repository(
        &self,
        command: ArchiveRepository,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    fn issue_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        principal_id: [u8; 16],
        scopes: Vec<String>,
        expires_at: String,
        previous_token: Option<[u8; 16]>,
    ) -> impl Future<Output = Result<IssuedCredential, IdentityError>> + Send;

    /// Revoke one token of the actor, of an agent the actor directly owns, or,
    /// for a workspace owner, of any principal. Others get `NotFound`.
    fn revoke_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        credential_id: [u8; 16],
    ) -> impl Future<Output = Result<CredentialRow, IdentityError>> + Send;

    /// Atomically revoke the named active credential and insert its replacement.
    fn rotate_credential(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        credential_id: [u8; 16],
    ) -> impl Future<Output = Result<IssuedCredential, IdentityError>> + Send;

    fn create_project(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        name: String,
        visibility: String,
        review_policy: String,
    ) -> impl Future<Output = Result<ProjectRow, IdentityError>> + Send;

    /// Requires a current workspace owner, or a current admin holding their own
    /// live, direct `projects.manage` grant on this project. Callers without that
    /// authority get `NotFound`, as for an unknown project.
    fn grant_project(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        project_id: [u8; 16],
        principal_id: [u8; 16],
        scopes: Vec<String>,
    ) -> impl Future<Output = Result<GrantRow, IdentityError>> + Send;

    /// Same authority as `grant_project`.
    fn revoke_project_grant(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        project_id: [u8; 16],
        grant_id: [u8; 16],
        expected_revision: i64,
    ) -> impl Future<Output = Result<GrantRow, IdentityError>> + Send;
}

#[derive(Clone, Debug)]
pub struct MemberRow {
    pub membership_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub display_name: String,
    pub role: String,
    pub revision: i64,
    pub status: &'static str,
}

#[derive(Clone, Debug)]
pub struct InvitationRow {
    pub invitation_id: [u8; 16],
    pub role: String,
    pub expires_at: String,
    pub status: &'static str,
}

#[derive(Clone, Debug)]
pub struct CredentialRow {
    pub credential_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub expires_at: String,
    pub scopes: Vec<String>,
    pub status: &'static str,
}

#[derive(Clone, Debug)]
pub struct ProjectRow {
    pub project_id: [u8; 16],
    pub name: String,
    pub revision: i64,
    pub created_at: String,
    pub visibility: String,
    pub review_policy: String,
}

#[derive(Clone, Debug)]
pub struct GrantRow {
    pub grant_id: [u8; 16],
    pub project_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub revision: i64,
    pub scopes: Vec<String>,
    pub status: &'static str,
}
