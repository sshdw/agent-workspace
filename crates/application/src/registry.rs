//! Agent registry ports. Child proofs are never returned to a parent.

use std::future::Future;

use crate::identity::IdentityError;

#[derive(Clone, Debug)]
pub struct AgentRow {
    pub agent_id: [u8; 16],
    pub display_name: String,
    pub owner_id: [u8; 16],
    pub parent_agent_id: Option<[u8; 16]>,
    pub revision: i64,
    pub lifecycle: String,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct AgentSessionRow {
    pub session_id: [u8; 16],
    pub agent_id: [u8; 16],
    pub last_seen_at: String,
    pub ended_at: Option<String>,
}

pub trait RegistryStore: Clone + Send + Sync + 'static {
    fn register_agent(
        &self,
        workspace_id: [u8; 16],
        owner_principal: [u8; 16],
        display_name: String,
        scopes: Vec<String>,
        parent_agent_id: Option<[u8; 16]>,
    ) -> impl Future<Output = Result<AgentRow, IdentityError>> + Send;

    fn open_session(
        &self,
        workspace_id: [u8; 16],
        agent_id: [u8; 16],
        token_id: [u8; 16],
        capabilities: String,
    ) -> impl Future<Output = Result<AgentSessionRow, IdentityError>> + Send;
}
