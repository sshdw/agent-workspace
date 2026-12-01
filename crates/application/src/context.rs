//! Task context check. The token is opaque and carries no instruction text.

use crate::task::Proof;

pub struct CheckContext {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub task_id: [u8; 16],
    pub task_revision: i64,
    pub context_version: String,
}
