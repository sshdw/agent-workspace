//! Local patch export and import. This does not run on the Hub and does not upload bytes.
#![cfg_attr(not(test), allow(dead_code))]

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use aw_domain::git;
use sha2::{Digest, Sha256};

const PATCH_BOUND: usize = 1_048_576;

pub struct Exclusion {
    pub path: String,
    pub reason: &'static str,
}

pub struct PatchBundle {
    pub patch: Vec<u8>,
    pub covered: Vec<String>,
    pub digest_hex: String,
    pub exclusions: Vec<Exclusion>,
    pub gap: Option<&'static str>,
}

pub fn export_patch(checkout: &Path) -> PatchBundle {
    let meta = match fs::symlink_metadata(checkout) {
        Ok(meta) => meta,
        Err(_) => return empty("checkout_missing"),
    };
    if meta.file_type().is_symlink() {
        return empty("link_escape");
    }
    if !meta.is_dir() {
        return empty("checkout_missing");
    }
    let status = match git(
        checkout,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    ) {
        Ok(output) if output.status.success() => output.stdout,
        _ => return empty("git_unavailable"),
    };
    let mut patch = Vec::new();
    let mut covered = Vec::new();
    let mut exclusions = Vec::new();
    let mut gap = None;
    for (raw, untracked) in status_paths(&status) {
        let Ok(path) = String::from_utf8(raw) else {
            exclusions.push(Exclusion {
                path: String::new(),
                reason: "unrepresentable",
            });
            continue;
        };
        if git::patch_path(&path).is_err() {
            exclusions.push(Exclusion {
                path,
                reason: "unrepresentable",
            });
            continue;
        }
        if git::secret_path(&path) {
            exclusions.push(Exclusion {
                path,
                reason: "secret",
            });
            continue;
        }
        let full = checkout.join(&path);
        let file_meta = match fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            Err(_) => {
                exclusions.push(Exclusion {
                    path,
                    reason: "missing",
                });
                continue;
            }
        };
        if file_meta.file_type().is_symlink() {
            exclusions.push(Exclusion {
                path,
                reason: "link",
            });
            continue;
        }
        if file_meta.is_dir() {
            exclusions.push(Exclusion {
                path,
                reason: "submodule",
            });
            continue;
        }
        let bytes = fs::read(&full).unwrap_or_default();
        if bytes.len() > PATCH_BOUND || bytes.contains(&0) {
            exclusions.push(Exclusion {
                path,
                reason: if bytes.contains(&0) {
                    "binary"
                } else {
                    "bounded"
                },
            });
            continue;
        }
        let chunk = if untracked {
            added_diff(&path, &bytes)
        } else {
            match git(
                checkout,
                &[
                    "diff",
                    "--binary",
                    "--no-color",
                    "--no-ext-diff",
                    "HEAD",
                    "--",
                    &path,
                ],
            ) {
                Ok(output) if output.status.success() => output.stdout,
                _ => {
                    exclusions.push(Exclusion {
                        path,
                        reason: "unrepresentable",
                    });
                    continue;
                }
            }
        };
        if patch.len() + chunk.len() > PATCH_BOUND {
            exclusions.push(Exclusion {
                path,
                reason: "bounded",
            });
            gap = Some("patch_bound");
            continue;
        }
        if chunk.is_empty() {
            exclusions.push(Exclusion {
                path,
                reason: "missing",
            });
            continue;
        }
        patch.extend_from_slice(&chunk);
        covered.push(path);
    }
    PatchBundle {
        digest_hex: digest(&patch),
        patch,
        covered,
        exclusions,
        gap,
    }
}

pub fn import_patch(patch: &[u8]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if patch.len() > PATCH_BOUND {
        return Err("patch_bound");
    }
    let paths = patch_targets(patch)?;
    let root = temp_root();
    fs::create_dir(&root).map_err(|_| "import_failed")?;
    let result = apply_in(&root, patch, &paths);
    let _ = fs::remove_dir_all(&root);
    result
}

fn apply_in(
    root: &Path,
    patch: &[u8],
    paths: &[String],
) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    let init = git(root, &["init"]).map_err(|_| "git_unavailable")?;
    if !init.status.success() {
        return Err("git_unavailable");
    }
    let file = root.join("inbound.patch");
    let mut output = fs::File::create(&file).map_err(|_| "import_failed")?;
    output.write_all(patch).map_err(|_| "import_failed")?;
    let applied = git(root, &["apply", "--whitespace=nowarn", "inbound.patch"])
        .map_err(|_| "git_unavailable")?;
    if !applied.status.success() {
        return Err("import_rejected");
    }
    let mut files = Vec::new();
    for path in paths {
        let bytes = fs::read(root.join(path)).map_err(|_| "import_rejected")?;
        files.push((path.clone(), bytes));
    }
    Ok(files)
}

fn patch_targets(patch: &[u8]) -> Result<Vec<String>, &'static str> {
    let text = std::str::from_utf8(patch).map_err(|_| "unrepresentable")?;
    if text.contains('\\') || text.contains('\0') {
        return Err("unsafe_path");
    }
    let mut paths = Vec::new();
    for line in text.lines() {
        if line.contains("120000") {
            return Err("link_escape");
        }
        let Some(rest) = line.strip_prefix("diff --git ") else {
            continue;
        };
        let Some((_, dest)) = rest.rsplit_once(" b/") else {
            return Err("unsafe_path");
        };
        git::patch_path(dest).map_err(|_| "unsafe_path")?;
        paths.push(dest.to_owned());
    }
    if !text.is_empty() && paths.is_empty() {
        return Err("not_a_patch");
    }
    Ok(paths)
}

fn added_diff(path: &str, bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push("");
    }
    let mut out = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out.into_bytes()
}

fn status_paths(bytes: &[u8]) -> Vec<(Vec<u8>, bool)> {
    let mut paths = Vec::new();
    let mut items = bytes
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty());
    while let Some(entry) = items.next() {
        if entry.len() < 4 {
            continue;
        }
        let untracked = entry.starts_with(b"??");
        let renamed = entry[0] == b'R' || entry[0] == b'C';
        if renamed {
            if let Some(path) = items.next() {
                paths.push((path.to_vec(), false));
            }
        } else {
            paths.push((entry[3..].to_vec(), untracked));
        }
    }
    paths
}

fn git(checkout: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = Command::new("git");
    command.arg("-C").arg(checkout).args(args);
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.output()
}

fn digest(bytes: &[u8]) -> String {
    let mut sha = Sha256::new();
    sha.update(bytes);
    sha.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn empty(gap: &'static str) -> PatchBundle {
    PatchBundle {
        patch: Vec::new(),
        covered: Vec::new(),
        digest_hex: digest(&[]),
        exclusions: Vec::new(),
        gap: Some(gap),
    }
}

fn temp_root() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("aw-patch-{nanos}-{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_round_trip_records_a_secret_exclusion() {
        let root = temp_root();
        fs::create_dir(&root).unwrap();
        assert!(git(&root, &["init"]).unwrap().status.success());
        assert!(
            git(&root, &["config", "user.email", "test@example.test"])
                .unwrap()
                .status
                .success()
        );
        assert!(
            git(&root, &["config", "user.name", "Test"])
                .unwrap()
                .status
                .success()
        );
        fs::write(root.join("README"), "base\n").unwrap();
        assert!(git(&root, &["add", "README"]).unwrap().status.success());
        assert!(
            git(&root, &["commit", "-m", "base"])
                .unwrap()
                .status
                .success()
        );
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/note.txt"), "hello portable\n").unwrap();
        fs::write(root.join(".env"), "SECRET=do-not-export\n").unwrap();
        let exported = export_patch(&root);
        let patch = String::from_utf8(exported.patch.clone()).unwrap();
        assert!(patch.contains("hello portable"), "{patch}");
        assert!(!patch.contains("SECRET=do-not-export"));
        assert!(
            exported
                .exclusions
                .iter()
                .any(|item| item.path == ".env" && item.reason == "secret")
        );
        assert!(exported.covered.iter().any(|path| path == "src/note.txt"));
        assert!(exported.gap.is_none());
        assert!(!exported.digest_hex.is_empty());
        let imported = import_patch(&exported.patch).unwrap();
        let note = imported
            .iter()
            .find(|(path, _)| path == "src/note.txt")
            .unwrap();
        assert_eq!(note.1, b"hello portable\n");
        assert!(imported.iter().all(|(path, _)| path != ".env"));
        let _ = fs::remove_dir_all(&root);
    }
}
