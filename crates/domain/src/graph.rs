//! Predecessor-cycle check. No I/O.
//!
//! A gray node reached again along predecessor edges is a cycle. That traversal
//! invariant is adapted from Apache Airflow 2.10.5 `airflow/utils/dag_cycle_tester.py`
//! lines 51–86 (Apache-2.0). Hub does not adopt Airflow execution or lock files.
//! The caller runs this inside the workspace-clock transaction.
//! <https://github.com/apache/airflow/blob/2.10.5/airflow/utils/dag_cycle_tester.py#L51-L86>

use std::collections::HashMap;

/// `edges` are `(dependent, predecessor)` pairs with the dependent's current
/// predecessors already removed. Returns whether `predecessors` would cycle.
pub fn replacement_cycles(
    task: [u8; 16],
    predecessors: &[[u8; 16]],
    edges: &[([u8; 16], [u8; 16])],
) -> bool {
    if predecessors.contains(&task) {
        return true;
    }
    let mut outgoing: HashMap<[u8; 16], Vec<[u8; 16]>> = HashMap::new();
    for (dependent, predecessor) in edges {
        outgoing.entry(*dependent).or_default().push(*predecessor);
    }
    outgoing.insert(task, predecessors.to_vec());
    let mut color: HashMap<[u8; 16], u8> = HashMap::new();
    let mut stack = vec![(task, 0usize)];
    color.insert(task, 1);
    while let Some((node, index)) = stack.pop() {
        let next = outgoing.get(&node).map(Vec::as_slice).unwrap_or(&[]);
        if index == next.len() {
            color.insert(node, 2);
            continue;
        }
        stack.push((node, index + 1));
        let predecessor = next[index];
        match color.get(&predecessor).copied().unwrap_or(0) {
            1 => return true,
            2 => {}
            _ => {
                color.insert(predecessor, 1);
                stack.push((predecessor, 0));
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: u8) -> [u8; 16] {
        [byte; 16]
    }

    #[test]
    fn inverse_edges_and_self_edges_cycle() {
        let left = id(1);
        let right = id(2);
        let existing = [(right, left)];
        assert!(replacement_cycles(left, &[right], &existing));
        assert!(replacement_cycles(left, &[left], &[]));
        assert!(!replacement_cycles(left, &[right], &[]));
    }

    #[test]
    fn a_longer_path_back_to_the_task_cycles() {
        let first = id(1);
        let second = id(2);
        let third = id(3);
        assert!(replacement_cycles(
            first,
            &[second],
            &[(second, third), (third, first)]
        ));
        assert!(!replacement_cycles(third, &[second], &[(second, id(4))]));
    }
}
