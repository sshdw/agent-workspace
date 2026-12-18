//! Stdio MCP needs an approved protected Hub credential profile resolver.
//! The temporary task smoke credential environment is not a bridge profile.

pub(super) fn blocked_reason() -> &'static str {
    "stdio MCP requires an approved named profile with protected Hub credential provisioning"
}
