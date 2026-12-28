//! Application ports used by Hub composition and persistence adapters.

use std::future::Future;

pub mod access;
pub mod artifact;
pub mod audit;
pub mod context;
pub mod git;
pub mod identity;
pub mod knowledge;
pub mod operation;
pub mod quota;
pub mod registry;
pub mod review;
pub mod scheduler_quota;
pub mod task;
pub mod workspace;

pub use aw_domain::Unavailable;

pub trait RuntimeReadiness: Clone + Send + Sync + 'static {
    /// Check the runtime datastore and supported schema without reading tenant data.
    fn check(&self) -> impl Future<Output = Result<(), Unavailable>> + Send;
}
