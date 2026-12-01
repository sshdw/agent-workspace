//! Relative artifact keys. A caller path is never a storage location.

use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RejectedKey;

/// Accept only a relative key with no parent segment, drive, or absolute root.
pub fn storage_key(raw: &str) -> Result<&str, RejectedKey> {
    if raw.is_empty()
        || raw.len() > 512
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.contains("..")
        || raw.starts_with('/')
        || raw.starts_with('.')
    {
        return Err(RejectedKey);
    }
    let path = Path::new(raw);
    if path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(RejectedKey);
    }
    let mut segments = 0;
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." || segment.starts_with('.') {
            return Err(RejectedKey);
        }
        if !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(RejectedKey);
        }
        segments += 1;
    }
    if segments == 0 {
        return Err(RejectedKey);
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_and_absolute_keys_are_rejected() {
        assert!(storage_key("../x").is_err());
        assert!(storage_key("staging/../../etc/passwd").is_err());
        assert!(storage_key("/etc/passwd").is_err());
        assert!(storage_key(r"staging\..\x").is_err());
        assert!(storage_key("C:/windows/system32").is_err());
        assert!(storage_key("blobs/.. /x").is_err());
        assert_eq!(
            storage_key("staging/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee/file.part").unwrap(),
            "staging/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee/file.part"
        );
    }
}
