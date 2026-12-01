//! Task text and baseline admission. No I/O.

pub const LEASE_SECONDS: i64 = 120;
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
}
