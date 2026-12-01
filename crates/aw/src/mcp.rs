//! Stdio MCP bridge is not implemented.
//!
//! BLOCKED: the pinned `rmcp` 3.12.0 server is not a product-workspace
//! dependency. A hand-rolled JSON-RPC framing layer would be a second protocol
//! stack. `aw` calls the Hub REST task routes, which use `TaskStore`.

#[allow(dead_code)]
pub const MCP_BRIDGE: &str = "blocked";

#[allow(dead_code)]
pub fn blocked_reason() -> &'static str {
    "rmcp 3.12.0 is approved in ADR-0001 but is absent from the product Cargo.lock; \
     a bespoke stdio MCP stack is rejected"
}
