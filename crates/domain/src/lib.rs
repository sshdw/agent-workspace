//! Shared domain values, independent of transport and persistence.

pub mod artifact;
pub mod budget;
pub mod graph;
pub mod identity;
pub mod knowledge;
pub mod ownership;
pub mod quota;
pub mod registry;
pub mod resource;
pub mod task;
pub mod workspace;

/// A required service dependency could not be verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;
