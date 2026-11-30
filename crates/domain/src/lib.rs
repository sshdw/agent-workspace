//! Shared domain values, independent of transport and persistence.

/// A required service dependency could not be verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;
