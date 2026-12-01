//! Identity use cases. Persistence adapters implement [`IdentityStore`].

use std::future::Future;

use aw_domain::Unavailable;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityError {
    Unavailable,
    InvalidRequest,
    InvalidCredential,
    AuthenticationRequired,
    PermissionDenied,
    OriginRejected,
    CsrfFailed,
    NotFound,
    Conflict,
    LastOwner,
    RevisionConflict,
    MediaType,
}

impl From<Unavailable> for IdentityError {
    fn from(_: Unavailable) -> Self {
        Self::Unavailable
    }
}

pub trait IdentityStore: Clone + Send + Sync + 'static {
    fn bootstrap(
        &self,
        command: Bootstrap,
    ) -> impl Future<Output = Result<BootstrapOutcome, IdentityError>> + Send;

    fn login(
        &self,
        command: Login,
    ) -> impl Future<Output = Result<SessionOutcome, IdentityError>> + Send;

    fn session(
        &self,
        proof_hex: &str,
    ) -> impl Future<Output = Result<SessionRow, IdentityError>> + Send;

    fn refresh(
        &self,
        proof_hex: &str,
    ) -> impl Future<Output = Result<SessionOutcome, IdentityError>> + Send;

    fn logout(&self, proof_hex: &str) -> impl Future<Output = Result<(), IdentityError>> + Send;

    fn accept_invitation(
        &self,
        command: AcceptInvite,
    ) -> impl Future<Output = Result<BootstrapOutcome, IdentityError>> + Send;

    fn resolve_bearer(
        &self,
        proof_hex: &str,
    ) -> impl Future<Output = Result<BearerPrincipal, IdentityError>> + Send;

    fn membership(
        &self,
        user_id: [u8; 16],
        workspace_id: [u8; 16],
    ) -> impl Future<Output = Result<MembershipRow, IdentityError>> + Send;
}

#[derive(Clone, Debug)]
pub struct Bootstrap {
    pub login_key: String,
    pub password: String,
    pub display_name: String,
    pub workspace_name: String,
}

#[derive(Clone, Debug)]
pub struct Login {
    pub login_key: String,
    pub password: String,
}

#[derive(Clone, Debug)]
pub struct AcceptInvite {
    pub invite_secret: String,
    pub login_key: Option<String>,
    pub password: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SessionOutcome {
    pub session: SessionRow,
    pub cookie: String,
    pub proof_hex: String,
}

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub user_id: [u8; 16],
    pub web_session_id: [u8; 16],
    pub display_name: String,
    pub idle_expires_at: String,
    pub principal_id: [u8; 16],
}

#[derive(Clone, Debug)]
pub struct BootstrapOutcome {
    pub session: SessionOutcome,
    pub workspace: WorkspaceRow,
}

#[derive(Clone, Debug)]
pub struct WorkspaceRow {
    pub workspace_id: [u8; 16],
    pub name: String,
    pub revision: i64,
    pub role: &'static str,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct MembershipRow {
    pub principal_id: [u8; 16],
    pub role: String,
    pub revision: i64,
}

#[derive(Clone, Debug)]
pub struct BearerPrincipal {
    pub workspace_id: [u8; 16],
    pub principal_id: [u8; 16],
    pub token_id: [u8; 16],
    pub kind: String,
    pub user_id: Option<[u8; 16]>,
    pub owner_principal_id: Option<[u8; 16]>,
    pub scopes: Vec<String>,
}
