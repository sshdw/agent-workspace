//! Task text and baseline admission. No I/O.

pub const LEASE_SECONDS: i64 = 120;
/// Initial absolute ownership ceiling from issuance. A retain hold's `renew_until` is tighter.
/// TBD-08 has not approved a production lease TTL; renewal cannot pass this fence.
pub const ABSOLUTE_LEASE_SECONDS: i64 = 12 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenewIdle {
    Advance(i128),
    Expired,
    FenceBlocks,
}

/// Advance the idle deadline from server time without passing the absolute fence.
pub fn renew_idle(
    now_us: i128,
    issued_us: i128,
    expires_us: i128,
    hold_ceiling_us: Option<i128>,
) -> RenewIdle {
    if expires_us <= now_us {
        return RenewIdle::Expired;
    }
    let idle = i128::from(LEASE_SECONDS).saturating_mul(1_000_000);
    let absolute = i128::from(ABSOLUTE_LEASE_SECONDS).saturating_mul(1_000_000);
    let mut fence = issued_us.saturating_add(absolute);
    if let Some(ceiling) = hold_ceiling_us {
        fence = fence.min(ceiling);
    }
    if now_us >= fence {
        return RenewIdle::Expired;
    }
    let next = now_us.saturating_add(idle).min(fence);
    if next <= now_us {
        return RenewIdle::Expired;
    }
    if next <= expires_us {
        RenewIdle::FenceBlocks
    } else {
        RenewIdle::Advance(next)
    }
}
pub const TITLE_MAX: usize = 200;
pub const TEXT_MAX: usize = 16_000;
pub const CRITERIA_MAX: usize = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskValidation {
    Title,
    Text,
    Priority,
    Criteria,
    Capability,
}

pub fn title(value: &str) -> Result<&str, TaskValidation> {
    bounded(value, TITLE_MAX, TaskValidation::Title)
}

pub fn body_text(value: &str) -> Result<&str, TaskValidation> {
    bounded(value, TEXT_MAX, TaskValidation::Text)
}

pub fn priority(value: i64) -> Result<i32, TaskValidation> {
    if (0..=100).contains(&value) {
        Ok(value as i32)
    } else {
        Err(TaskValidation::Priority)
    }
}

pub fn criteria(items: &[String]) -> Result<(), TaskValidation> {
    if items.is_empty() || items.len() > CRITERIA_MAX {
        return Err(TaskValidation::Criteria);
    }
    for item in items {
        body_text(item)?;
    }
    Ok(())
}

pub fn capability_id(value: &str) -> Result<&str, TaskValidation> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 100
        || !bytes[0].is_ascii_lowercase()
        || !bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
    {
        return Err(TaskValidation::Capability);
    }
    Ok(value)
}

fn bounded(value: &str, max_chars: usize, error: TaskValidation) -> Result<&str, TaskValidation> {
    let len = value.chars().count();
    if value.is_empty() || len > max_chars || value.contains('\0') {
        Err(error)
    } else {
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_priority_are_bounded() {
        assert!(title("").is_err());
        assert!(title("ship the baseline").is_ok());
        assert!(priority(-1).is_err());
        assert_eq!(priority(0).unwrap(), 0);
        assert!(capability_id("Tasks.Read").is_err());
        assert!(capability_id("tasks.read").is_ok());
    }

    #[test]
    fn renewal_stays_inside_the_absolute_fence() {
        let second = 1_000_000i128;
        let issued = 1_000 * second;
        let expires = issued + i128::from(LEASE_SECONDS) * second;
        let now = issued + 5 * second;
        match renew_idle(now, issued, expires, None) {
            RenewIdle::Advance(next) => {
                assert!(next > expires);
                assert!(next <= issued + i128::from(ABSOLUTE_LEASE_SECONDS) * second);
            }
            other => panic!("expected an advance, got {other:?}"),
        }
        assert_eq!(
            renew_idle(expires, issued, expires, None),
            RenewIdle::Expired
        );
        let proposed = now + i128::from(LEASE_SECONDS) * second;
        assert_eq!(
            renew_idle(now, issued, expires, Some(expires + 10 * second)),
            RenewIdle::Advance(proposed)
        );
        let tight = expires + 2 * second;
        assert_eq!(
            renew_idle(now, issued, expires, Some(tight)),
            RenewIdle::Advance(tight)
        );
        assert_eq!(
            renew_idle(now, issued, expires, Some(expires)),
            RenewIdle::FenceBlocks
        );
    }
}
