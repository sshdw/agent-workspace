//! Resource selector normalization and overlap. No I/O and no filesystem access.
//!
//! Selectors are repository-relative scope. Hub does not resolve a checkout,
//! follow symlinks, or stop another process from writing. `advisory` is the only
//! protection this package can record.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidSelector;

pub const PROFILE: &str = "posix-case-sensitive";
pub const OVERRIDE_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceClass {
    File,
    Directory,
    Migration,
    Contract,
    Logical,
}

impl ResourceClass {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "file" => Some(Self::File),
            "directory" => Some(Self::Directory),
            "migration" => Some(Self::Migration),
            "contract" => Some(Self::Contract),
            "logical" => Some(Self::Logical),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Migration => "migration",
            Self::Contract => "contract",
            Self::Logical => "logical",
        }
    }

    pub fn typed(self) -> bool {
        matches!(self, Self::Migration | Self::Contract | Self::Logical)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessMode {
    Shared,
    Exclusive,
}

impl AccessMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "shared" => Some(Self::Shared),
            "exclusive" => Some(Self::Exclusive),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Exclusive => "exclusive",
        }
    }
}

/// Verified means a stored worktree row whose status is `verified`.
/// Anything missing, reported, or unknown stays unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorktreeProof {
    Verified,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Assessment {
    Clear,
    Block,
    Warn,
    Indeterminate,
}

impl Assessment {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Block => "block",
            Self::Warn => "warn",
            Self::Indeterminate => "indeterminate",
        }
    }

    pub fn blocks(self) -> bool {
        matches!(self, Self::Block | Self::Indeterminate)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Scope<'a> {
    pub class: ResourceClass,
    pub selector: &'a str,
    pub access: AccessMode,
    pub proof: WorktreeProof,
    pub worktree: Option<[u8; 16]>,
    pub repository: [u8; 16],
}

/// Reject absolute, UNC, drive, parent, and unsupported glob forms.
/// `**` and a directory `path/**` are the only wildcards.
pub fn normalize(class: ResourceClass, raw: &str) -> Result<String, InvalidSelector> {
    if raw.is_empty()
        || raw.chars().count() > 1024
        || raw.chars().any(|char| char.is_control() || char == '\\')
    {
        return Err(InvalidSelector);
    }
    if raw.starts_with('/') || raw.contains(':') {
        return Err(InvalidSelector);
    }
    if raw == "**" {
        return if class == ResourceClass::Directory {
            Ok("**".to_owned())
        } else {
            Err(InvalidSelector)
        };
    }
    let (body, descendants) = if let Some(prefix) = raw.strip_suffix("/**") {
        if class != ResourceClass::Directory || prefix.is_empty() {
            return Err(InvalidSelector);
        }
        (prefix, true)
    } else {
        if raw.contains('*') || raw.contains('?') || raw.contains('[') || raw.contains(']') {
            return Err(InvalidSelector);
        }
        (raw, false)
    };
    if body.contains('*') || body.contains('?') || body.contains('[') || body.contains(']') {
        return Err(InvalidSelector);
    }
    let mut parts = Vec::new();
    for segment in body.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(InvalidSelector);
        }
        parts.push(segment);
    }
    let mut joined = parts.join("/");
    if descendants {
        joined.push_str("/**");
    }
    Ok(joined)
}

pub fn assess(requested: Scope<'_>, held: Scope<'_>) -> Assessment {
    if requested.repository != held.repository {
        return Assessment::Clear;
    }
    let exclusive =
        requested.access == AccessMode::Exclusive || held.access == AccessMode::Exclusive;
    let overlaps = scopes_overlap(
        requested.class,
        requested.selector,
        held.class,
        held.selector,
    );
    if !overlaps || !exclusive {
        return Assessment::Clear;
    }
    if requested.class.typed() || held.class.typed() {
        return Assessment::Block;
    }
    match (
        requested.proof,
        held.proof,
        requested.worktree,
        held.worktree,
    ) {
        (WorktreeProof::Verified, WorktreeProof::Verified, Some(left), Some(right))
            if left == right =>
        {
            Assessment::Block
        }
        (WorktreeProof::Verified, WorktreeProof::Verified, Some(left), Some(right))
            if left != right =>
        {
            Assessment::Warn
        }
        _ => Assessment::Indeterminate,
    }
}

fn scopes_overlap(
    left_class: ResourceClass,
    left: &str,
    right_class: ResourceClass,
    right: &str,
) -> bool {
    if left_class.typed() || right_class.typed() {
        return left_class == right_class && left == right;
    }
    path_overlap(left, right)
}

fn path_overlap(left: &str, right: &str) -> bool {
    if left == "**" || right == "**" {
        return true;
    }
    let (left_base, left_wild) = split(left);
    let (right_base, right_wild) = split(right);
    if left_wild && covers(left_base, right_base) {
        return true;
    }
    if right_wild && covers(right_base, left_base) {
        return true;
    }
    left_base == right_base
}

fn split(selector: &str) -> (&str, bool) {
    match selector.strip_suffix("/**") {
        Some(prefix) => (prefix, true),
        None => (selector, false),
    }
}

fn covers(directory: &str, path: &str) -> bool {
    path == directory || path.starts_with(&format!("{directory}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope<'a>(
        class: ResourceClass,
        selector: &'a str,
        access: AccessMode,
        proof: WorktreeProof,
        worktree: Option<[u8; 16]>,
    ) -> Scope<'a> {
        Scope {
            class,
            selector,
            access,
            proof,
            worktree,
            repository: [7; 16],
        }
    }

    #[test]
    fn normalization_rejects_parent_and_absolute_paths() {
        assert!(normalize(ResourceClass::File, "/etc/passwd").is_err());
        assert!(normalize(ResourceClass::File, "a/../../b").is_err());
        assert!(normalize(ResourceClass::File, r"a\b").is_err());
        assert!(normalize(ResourceClass::Directory, "src/**").is_ok());
        assert_eq!(
            normalize(ResourceClass::File, "src//lib.rs").unwrap_err(),
            InvalidSelector
        );
        assert_eq!(normalize(ResourceClass::Directory, "**").unwrap(), "**");
    }

    #[test]
    fn missing_worktree_identity_is_indeterminate() {
        let requested = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Exclusive,
            WorktreeProof::Unknown,
            None,
        );
        let held = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Exclusive,
            WorktreeProof::Unknown,
            None,
        );
        assert_eq!(assess(requested, held), Assessment::Indeterminate);
        assert!(Assessment::Indeterminate.blocks());
    }

    #[test]
    fn verified_worktrees_block_or_warn_without_claiming_enforcement() {
        let same = scope(
            ResourceClass::Directory,
            "src/**",
            AccessMode::Exclusive,
            WorktreeProof::Verified,
            Some([1; 16]),
        );
        let child = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Exclusive,
            WorktreeProof::Verified,
            Some([1; 16]),
        );
        assert_eq!(assess(child, same), Assessment::Block);
        let other = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Exclusive,
            WorktreeProof::Verified,
            Some([2; 16]),
        );
        assert_eq!(assess(child, other), Assessment::Warn);
        assert!(!Assessment::Warn.blocks());
        let shared = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Shared,
            WorktreeProof::Verified,
            Some([1; 16]),
        );
        let shared_held = scope(
            ResourceClass::File,
            "src/lib.rs",
            AccessMode::Shared,
            WorktreeProof::Verified,
            Some([1; 16]),
        );
        assert_eq!(assess(shared, shared_held), Assessment::Clear);
    }

    #[test]
    fn logical_resources_conflict_across_verified_worktrees() {
        let left = scope(
            ResourceClass::Logical,
            "deploy",
            AccessMode::Exclusive,
            WorktreeProof::Verified,
            Some([1; 16]),
        );
        let right = scope(
            ResourceClass::Logical,
            "deploy",
            AccessMode::Exclusive,
            WorktreeProof::Verified,
            Some([2; 16]),
        );
        assert_eq!(assess(left, right), Assessment::Block);
        assert!(!path_overlap("src", "src/lib.rs"));
        assert!(path_overlap("src/**", "src/lib.rs"));
    }
}
