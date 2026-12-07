//! Review validity is bound to one immutable result version. No I/O.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewerKind {
    Human,
    Agent,
    Ci,
}

impl ReviewerKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "human" => Some(Self::Human),
            "agent" => Some(Self::Agent),
            "ci" => Some(Self::Ci),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Ci => "ci",
        }
    }
}

/// Principal kind is the source of truth. A service principal is not a reviewer.
pub fn reviewer_from_principal(kind: &str) -> Option<ReviewerKind> {
    match kind {
        "human" => Some(ReviewerKind::Human),
        "agent" => Some(ReviewerKind::Agent),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyGate {
    pub require_review: bool,
    pub allowed: Vec<String>,
    pub checks: Vec<String>,
    pub critical: bool,
    pub architecture: bool,
}

impl PolicyGate {
    pub fn human_required(&self) -> bool {
        self.critical
            || self.architecture
            || (!self.allowed.is_empty() && self.allowed.iter().all(|kind| kind == "human"))
    }

    pub fn review_exit_required(&self) -> bool {
        self.require_review || self.human_required() || !self.checks.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredVerdict {
    pub result: [u8; 16],
    pub kind: ReviewerKind,
    pub approved: bool,
    pub verified_checks: Vec<String>,
}

pub fn reviewer_may_submit(policy: &PolicyGate, kind: ReviewerKind) -> bool {
    if kind == ReviewerKind::Ci {
        return false;
    }
    if policy.human_required() {
        return kind == ReviewerKind::Human;
    }
    policy.allowed.is_empty() || policy.allowed.iter().any(|item| item == kind.as_str())
}

fn verdict_satisfies(policy: &PolicyGate, current: [u8; 16], verdict: &StoredVerdict) -> bool {
    if !verdict.approved || verdict.result != current {
        return false;
    }
    // Reported CI is not a verified check and cannot satisfy a gate.
    if verdict.kind == ReviewerKind::Ci || !reviewer_may_submit(policy, verdict.kind) {
        return false;
    }
    policy
        .checks
        .iter()
        .all(|check| verdict.verified_checks.iter().any(|have| have == check))
}

/// True when completion must return `review_required`.
pub fn blocks_completion(
    policy: &PolicyGate,
    current: [u8; 16],
    verdicts: &[StoredVerdict],
) -> bool {
    if !policy.review_exit_required() {
        return false;
    }
    !verdicts
        .iter()
        .any(|verdict| verdict_satisfies(policy, current, verdict))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(critical: bool, allowed: &[&str]) -> PolicyGate {
        PolicyGate {
            require_review: true,
            allowed: allowed.iter().map(|item| (*item).to_owned()).collect(),
            checks: vec!["build".to_owned()],
            critical,
            architecture: false,
        }
    }

    fn verdict(result: [u8; 16], kind: ReviewerKind, verified: bool) -> StoredVerdict {
        StoredVerdict {
            result,
            kind,
            approved: true,
            verified_checks: if verified {
                vec!["build".to_owned()]
            } else {
                Vec::new()
            },
        }
    }

    #[test]
    fn approval_of_result_v1_does_not_cover_result_v2() {
        let v1 = [1; 16];
        let v2 = [2; 16];
        let gate = policy(false, &["human"]);
        let old = verdict(v1, ReviewerKind::Human, true);
        assert!(!blocks_completion(&gate, v1, std::slice::from_ref(&old)));
        assert!(blocks_completion(&gate, v2, &[old]));
    }

    #[test]
    fn agent_and_reported_ci_do_not_satisfy_a_human_gate() {
        let current = [9; 16];
        let gate = PolicyGate {
            require_review: true,
            allowed: vec!["human".to_owned()],
            checks: vec![],
            critical: true,
            architecture: true,
        };
        assert!(!reviewer_may_submit(&gate, ReviewerKind::Agent));
        assert!(reviewer_may_submit(&gate, ReviewerKind::Human));
        assert!(blocks_completion(
            &gate,
            current,
            &[verdict(current, ReviewerKind::Agent, true)]
        ));
        assert!(blocks_completion(
            &gate,
            current,
            &[StoredVerdict {
                result: current,
                kind: ReviewerKind::Ci,
                approved: true,
                verified_checks: vec![],
            }]
        ));
        assert!(!blocks_completion(
            &gate,
            current,
            &[verdict(current, ReviewerKind::Human, true)]
        ));
    }
}
