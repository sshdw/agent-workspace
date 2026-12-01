//! Internal budget comparisons. A budget never grants provider quota.

use crate::quota::Amount;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BudgetWindow<'a> {
    pub kind: &'a str,
    pub semantics: &'a str,
    pub duration_seconds: Option<i64>,
}

pub fn windows_compatible(left: BudgetWindow<'_>, right: BudgetWindow<'_>) -> bool {
    left.kind == right.kind
        && left.semantics == right.semantics
        && left.duration_seconds == right.duration_seconds
        && left.semantics != "unknown"
}

/// Hard-block only from a complete comparable aggregate. Unknown use does not block.
pub fn budget_hard_blocks(
    window_comparable: bool,
    unit_compatible: bool,
    used: Option<&Amount>,
    limit: &Amount,
) -> bool {
    if !window_comparable || !unit_compatible {
        return false;
    }
    match used {
        Some(used) => used.cmp_amount(limit).is_ge(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::parse_amount;

    #[test]
    fn unknown_and_incompatible_budgets_do_not_block() {
        let limit = parse_amount("5").unwrap();
        let used = parse_amount("5").unwrap();
        let under = parse_amount("4.9").unwrap();
        assert!(budget_hard_blocks(true, true, Some(&used), &limit));
        assert!(!budget_hard_blocks(true, true, Some(&under), &limit));
        assert!(!budget_hard_blocks(true, true, None, &limit));
        assert!(!budget_hard_blocks(false, true, Some(&used), &limit));
        assert!(!budget_hard_blocks(true, false, Some(&used), &limit));
        let fixed = BudgetWindow {
            kind: "five_hour",
            semantics: "fixed",
            duration_seconds: Some(18_000),
        };
        let unknown = BudgetWindow {
            kind: "five_hour",
            semantics: "unknown",
            duration_seconds: Some(18_000),
        };
        assert!(windows_compatible(fixed, fixed));
        assert!(!windows_compatible(fixed, unknown));
    }
}
