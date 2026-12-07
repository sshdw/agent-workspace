//! Git link kinds, immutable link revision, and patch path safety. No I/O.

/// `aw.git_links` has no revision column. The wire revision stays at 1.
pub const LINK_REVISION: i64 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkDisposition {
    /// Persist this CHECK-legal kind unchanged in `aw.git_links`.
    Link(&'static str),
    /// Persist the observation in `aw.worktrees`, not as a git link kind.
    Worktree,
    /// The wire kind cannot be stored without changing its meaning.
    Reject,
}

/// Do not coerce `review` or `worktree` into a different stored git-link kind.
pub fn disposition(kind: &str) -> LinkDisposition {
    match kind {
        "branch" => LinkDisposition::Link("branch"),
        "commit" => LinkDisposition::Link("commit"),
        "diff" => LinkDisposition::Link("diff"),
        "pull_request" => LinkDisposition::Link("pull_request"),
        "ci" => LinkDisposition::Link("ci"),
        "merge" => LinkDisposition::Link("merge"),
        "worktree" => LinkDisposition::Worktree,
        _ => LinkDisposition::Reject,
    }
}

pub fn accept_link_revision(expected: i64) -> bool {
    expected == LINK_REVISION
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsafePatchPath;

/// Reject absolute, drive, NUL, backslash, empty, `.`, `..`, and link escapes.
pub fn patch_path(path: &str) -> Result<(), UnsafePatchPath> {
    if path.is_empty()
        || path.len() > 1024
        || path
            .chars()
            .any(|char| char.is_control() || char == '\\' || char == ':')
        || path.starts_with('/')
        || path.starts_with('~')
    {
        return Err(UnsafePatchPath);
    }
    let mut depth = 0i32;
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(UnsafePatchPath);
        }
        depth += 1;
        if depth > 64 {
            return Err(UnsafePatchPath);
        }
    }
    Ok(())
}

pub fn secret_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower == "id_rsa"
        || lower == "id_dsa"
        || lower == "credentials.json"
        || lower == "secrets.json"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_kind_is_rejected_and_worktree_is_not_coerced() {
        assert_eq!(disposition("review"), LinkDisposition::Reject);
        assert_eq!(disposition("worktree"), LinkDisposition::Worktree);
        assert_eq!(disposition("commit"), LinkDisposition::Link("commit"));
        assert_eq!(
            disposition("pull_request"),
            LinkDisposition::Link("pull_request")
        );
        assert!(accept_link_revision(LINK_REVISION));
        assert!(!accept_link_revision(2));
    }

    #[test]
    fn patch_paths_reject_escapes() {
        assert!(patch_path("src/lib.rs").is_ok());
        for path in [
            "",
            ".",
            "..",
            "../etc/passwd",
            "foo/../../etc/passwd",
            "/etc/passwd",
            "C:foo",
            "a\\b",
            "a\0b",
            "foo//bar",
            "./secret",
        ] {
            assert!(patch_path(path).is_err(), "{path}");
        }
        assert!(secret_path(".env"));
        assert!(secret_path("nested/id_rsa"));
        assert!(!secret_path("src/lib.rs"));
    }
}
