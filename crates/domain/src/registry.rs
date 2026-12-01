//! Agent lineage ceilings. Enforced transactionally by persistence.

pub const MAX_PARENT_EDGES: i64 = 3;
pub const MAX_DIRECT_CHILDREN: i64 = 10;
pub const MAX_ACTIVE_DESCENDANTS: i64 = 50;
pub const MAX_REGISTERED_DESCENDANTS: i64 = 100;
pub const CHILD_LIFETIME_HOURS: i64 = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineageError {
    Cycle,
    DepthExceeded,
    DirectChildrenExceeded,
    ActiveDescendantsExceeded,
    RegisteredDescendantsExceeded,
}

pub fn check_child_slot(
    parent_depth: i64,
    direct_children: i64,
    active_descendants: i64,
    registered_descendants: i64,
) -> Result<(), LineageError> {
    if parent_depth >= MAX_PARENT_EDGES {
        return Err(LineageError::DepthExceeded);
    }
    if direct_children >= MAX_DIRECT_CHILDREN {
        return Err(LineageError::DirectChildrenExceeded);
    }
    if active_descendants >= MAX_ACTIVE_DESCENDANTS {
        return Err(LineageError::ActiveDescendantsExceeded);
    }
    if registered_descendants >= MAX_REGISTERED_DESCENDANTS {
        return Err(LineageError::RegisteredDescendantsExceeded);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lineage_ceilings_are_fail_closed() {
        assert!(check_child_slot(2, 9, 49, 99).is_ok());
        assert_eq!(
            check_child_slot(3, 0, 0, 0).unwrap_err(),
            LineageError::DepthExceeded
        );
        assert_eq!(
            check_child_slot(0, 10, 0, 0).unwrap_err(),
            LineageError::DirectChildrenExceeded
        );
    }
}
