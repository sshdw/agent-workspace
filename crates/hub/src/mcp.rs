//! HTTP MCP is not mounted.
//!
//! BLOCKED: `rmcp` 3.12.0 is the approved SDK (ADR-0001), but it is not a
//! product-workspace dependency. Linking it would import a transitive graph
//! that is not in the locked product build. A bespoke JSON-RPC server would be
//! a second protocol stack, which TASK-03 rejects. REST and the `aw` CLI call
//! `aw_application::task::TaskStore` directly.

#[allow(dead_code)]
pub const MCP_TRANSPORT: &str = "blocked";

#[allow(dead_code)]
pub fn blocked_reason() -> &'static str {
    "rmcp 3.12.0 is approved in ADR-0001 but is absent from the product Cargo.lock; \
     adding it pulls an unreviewed transitive graph, and a bespoke MCP stack is rejected"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_is_not_reported_as_available() {
        assert_eq!(MCP_TRANSPORT, "blocked");
        assert!(blocked_reason().contains("rmcp 3.12.0"));
    }
}
