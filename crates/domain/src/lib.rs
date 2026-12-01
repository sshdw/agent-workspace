//! Shared domain values, independent of transport and persistence.

pub mod identity;
pub mod ownership;
pub mod registry;
pub mod task;
pub mod workspace;

/// A required service dependency could not be verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;
