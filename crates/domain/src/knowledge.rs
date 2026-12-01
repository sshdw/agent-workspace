//! Knowledge kinds. Content is data and is never a command.

pub const KINDS: &[&str] = &[
    "note",
    "decision",
    "research",
    "spec",
    "known_issue",
    "runbook",
    "incident",
    "review",
    "artifact",
    "contract",
];

pub fn parse_kind(value: &str) -> Option<&'static str> {
    KINDS.iter().copied().find(|kind| *kind == value)
}

/// Architecture decisions and contracts need an independent human approver.
pub fn requires_independent_human(kind: &str) -> bool {
    matches!(kind, "decision" | "contract")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_kind_is_recognized() {
        for kind in KINDS {
            assert_eq!(parse_kind(kind), Some(*kind));
        }
        assert!(parse_kind("command").is_none());
        assert!(requires_independent_human("decision"));
        assert!(requires_independent_human("contract"));
        assert!(!requires_independent_human("note"));
    }
}
