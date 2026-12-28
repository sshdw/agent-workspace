//! Timeline and audit reads. Authorization stays in the persistence transaction.

use crate::task::Proof;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivityKind {
    Timeline,
    Audit,
    Export,
}

/// One page of timeline, audit, or audit export.
pub struct ActivityRead {
    pub proof: Proof,
    pub workspace_id: [u8; 16],
    pub kind: ActivityKind,
    pub limit: i64,
    pub cursor: Option<String>,
    pub cursor_key: [u8; 32],
    pub incarnation: [u8; 16],
    pub project_id: Option<[u8; 16]>,
    pub principal_id: Option<[u8; 16]>,
    pub entity_id: Option<[u8; 16]>,
    pub action: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub oldest: bool,
}
