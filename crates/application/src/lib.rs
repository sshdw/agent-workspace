//! Application ports used by Hub composition and persistence adapters.

use std::future::Future;

pub use aw_domain::Unavailable;

pub trait RuntimeReadiness: Clone + Send + Sync + 'static {
    /// Check the runtime datastore and supported schema without reading tenant data.
    fn check(&self) -> impl Future<Output = Result<(), Unavailable>> + Send;
}
