//! Shared domain values, independent of transport and persistence.

pub mod identity;
pub mod registry;
pub mod workspace;

/// A required service dependency could not be verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;
