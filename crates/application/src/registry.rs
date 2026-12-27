//! Agent registry ports. Child proofs are never returned to a parent.

use std::future::Future;

use crate::{
    identity::IdentityError,
    task::{Proof, TaskFailure, TaskOutcome},
};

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

pub struct HeartbeatSession {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub agent_id: [u8; 16],
    pub session_id: [u8; 16],
    pub work_state: String,
    pub active_task_ids: Vec<[u8; 16]>,
    pub active_operation_ids: Vec<[u8; 16]>,
    pub incarnation: [u8; 16],
}

pub struct CloseSession {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub agent_id: [u8; 16],
    pub session_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
    pub incarnation: [u8; 16],
}

pub struct UpdateAgent {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub agent_id: [u8; 16],
    pub expected_revision: i64,
    pub display_name: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub lifetime_expires_at: Option<String>,
}

pub struct DeregisterAgent {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub operation_id: [u8; 16],
    pub agent_id: [u8; 16],
    pub expected_revision: i64,
    pub reason: String,
}

pub trait RegistryStore: Clone + Send + Sync + 'static {
    /// The caller becomes the owner. Their proof is checked under the workspace clock.
    fn register_agent(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        display_name: String,
        parent_agent_id: Option<[u8; 16]>,
    ) -> impl Future<Output = Result<AgentRow, IdentityError>> + Send;

    /// Requires a live bearer of this agent with `agents.session`, and an owner whose
    /// current role allows it. The session is bound to that bearer.
    fn open_session(
        &self,
        proof: Proof,
        workspace_id: [u8; 16],
        agent_id: [u8; 16],
        capabilities: String,
    ) -> impl Future<Output = Result<AgentSessionRow, IdentityError>> + Send;

    /// Record observed presence. Does not renew a lease.
    fn heartbeat_session(
        &self,
        command: HeartbeatSession,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// End the bound session and recover live work owned by that session.
    fn close_session(
        &self,
        command: CloseSession,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// Edit metadata or narrow the agent's stored authority ceiling.
    fn update_agent(
        &self,
        command: UpdateAgent,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;

    /// End registry participation and recover live work owned by the agent.
    fn deregister_agent(
        &self,
        command: DeregisterAgent,
    ) -> impl Future<Output = Result<TaskOutcome, TaskFailure>> + Send;
}
