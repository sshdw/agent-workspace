//! Deterministic quota eligibility. Unknown and stale evidence does not block.

use aw_domain::quota::Freshness;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum AvailabilityClass {
    KnownEligible,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerCandidate {
    pub agent_id: [u8; 16],
    pub class: AvailabilityClass,
    pub active_work: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolEvidence {
    pub verified: bool,
    pub freshness: Freshness,
    pub exhausted: bool,
    pub limit_known: bool,
    pub rate_limited_without_balance: bool,
    pub disputed: bool,
    pub unavailable_source: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplacementDecision {
    pub ranked_agent_ids: Vec<[u8; 16]>,
    pub selected: Option<[u8; 16]>,
}

pub fn pool_blocks_claim(evidence: &PoolEvidence) -> bool {
    if evidence.disputed
        || evidence.unavailable_source
        || evidence.rate_limited_without_balance
        || !evidence.verified
        || !evidence.limit_known
        || evidence.freshness != Freshness::Fresh
    {
        return false;
    }
    evidence.exhausted
}

pub fn rank_workers(mut workers: Vec<WorkerCandidate>) -> Vec<WorkerCandidate> {
    workers.sort_by(|left, right| {
        left.class
            .cmp(&right.class)
            .then(left.active_work.cmp(&right.active_work))
            .then(left.agent_id.cmp(&right.agent_id))
    });
    workers
}

/// The claim path does not invent a handoff. A selection counts only when the
/// existing handoff path actually chose an eligible agent.
pub fn replacement_from_handoff(
    ranked: Vec<WorkerCandidate>,
    handoff_selected: Option<[u8; 16]>,
) -> ReplacementDecision {
    let ranked_agent_ids = rank_workers(ranked)
        .into_iter()
        .map(|worker| worker.agent_id)
        .collect::<Vec<_>>();
    let selected = handoff_selected.filter(|agent_id| ranked_agent_ids.contains(agent_id));
    ReplacementDecision {
        ranked_agent_ids,
        selected,
    }
}

pub fn exhaustion_reason(kind: &str, id: &str, selected: bool) -> String {
    let selection = if selected {
        "a replacement was selected"
    } else {
        "no eligible replacement was selected"
    };
    format!("confirmed fresh verified exhaustion of {kind} {id}; {selection}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_stale_and_rate_limits_do_not_block_or_reorder_past_eligibility() {
        let fresh = PoolEvidence {
            verified: true,
            freshness: Freshness::Fresh,
            exhausted: true,
            limit_known: true,
            rate_limited_without_balance: false,
            disputed: false,
            unavailable_source: false,
        };
        assert!(pool_blocks_claim(&fresh));
        assert!(!pool_blocks_claim(&PoolEvidence {
            freshness: Freshness::Stale,
            ..fresh
        }));
        assert!(!pool_blocks_claim(&PoolEvidence {
            freshness: Freshness::Unknown,
            ..fresh
        }));
        assert!(!pool_blocks_claim(&PoolEvidence {
            verified: false,
            ..fresh
        }));
        assert!(!pool_blocks_claim(&PoolEvidence {
            rate_limited_without_balance: true,
            limit_known: false,
            ..fresh
        }));
        assert!(!pool_blocks_claim(&PoolEvidence {
            unavailable_source: true,
            ..fresh
        }));
        assert!(!pool_blocks_claim(&PoolEvidence {
            disputed: true,
            ..fresh
        }));
        let known = WorkerCandidate {
            agent_id: [2; 16],
            class: AvailabilityClass::KnownEligible,
            active_work: 3,
        };
        let lighter = WorkerCandidate {
            agent_id: [9; 16],
            class: AvailabilityClass::KnownEligible,
            active_work: 1,
        };
        let unknown = WorkerCandidate {
            agent_id: [1; 16],
            class: AvailabilityClass::Unknown,
            active_work: 0,
        };
        let same = WorkerCandidate {
            agent_id: [0; 16],
            class: AvailabilityClass::KnownEligible,
            active_work: 1,
        };
        let ranked = rank_workers(vec![unknown, known, lighter, same]);
        assert_eq!(
            ranked
                .iter()
                .map(|worker| worker.agent_id[0])
                .collect::<Vec<_>>(),
            vec![0, 9, 2, 1]
        );
        let decision = replacement_from_handoff(ranked, None);
        assert!(decision.selected.is_none());
        assert!(exhaustion_reason("pool", "abc", false).contains("no eligible replacement"));
    }
}
