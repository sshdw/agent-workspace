//! Exact attempt, lease and generation tuple. No I/O.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ownership {
    pub attempt_id: [u8; 16],
    pub lease_id: [u8; 16],
    pub generation: i64,
}

impl Ownership {
    pub fn new(attempt_id: [u8; 16], lease_id: [u8; 16], generation: i64) -> Option<Self> {
        if generation < 1 {
            None
        } else {
            Some(Self {
                attempt_id,
                lease_id,
                generation,
            })
        }
    }
}
