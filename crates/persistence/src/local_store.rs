//! Private artifact bytes. Paths are server-built and confined to the configured root.
//!
//! Staged publication follows the shape of ORAS Go v3.0.0 `(*Storage).ingest`
//! (https://github.com/oras-project/oras-go/blob/v3.0.0/content/oci/storage.go, Apache-2.0):
//! exclusive temporary creation, digest verification, then a no-clobber promotion.
//! This store adds its own root confinement and does not import that module.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};

#[cfg(target_os = "linux")]
use std::fs::OpenOptions;

use aw_domain::artifact::{self, RejectedKey};
use sha2::{Digest, Sha256};

pub const MAX_BLOB_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Rejected,
    Mismatch,
    Exists,
    TooLarge,
    Unverified,
    Failed(&'static str),
}

/// Linux uapi open flags. They differ by architecture, so unknown targets fail closed.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const O_NOFOLLOW: i32 = 0x20000;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const O_DIRECTORY: i32 = 0x10000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0x8000;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const O_DIRECTORY: i32 = 0x4000;

pub fn staging_key(workspace: uuid::Uuid, upload: uuid::Uuid) -> String {
    format!("staging/{workspace}/{upload}.part")
}

pub fn blob_key(workspace: uuid::Uuid, digest_hex: &str) -> Result<String, StoreError> {
    if digest_hex.len() != 64 || !digest_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StoreError::Rejected);
    }
    let prefix = &digest_hex[..2];
    Ok(format!("blobs/{workspace}/sha256/{prefix}/{digest_hex}"))
}

pub fn write_new(root: &Path, key: &str, bytes: &[u8]) -> Result<(), StoreError> {
    artifact::storage_key(key).map_err(|RejectedKey| StoreError::Rejected)?;
    if bytes.len() as u64 > MAX_BLOB_BYTES {
        return Err(StoreError::TooLarge);
    }
    linux_gate()?;
    let path = confined_path(root, key)?;
    ensure_parent(root, &path)?;
    let mut file = create_exclusive(&path)?;
    file.write_all(bytes)
        .map_err(|_| StoreError::Failed("write"))?;
    file.sync_all()
        .map_err(|_| StoreError::Failed("sync-file"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| StoreError::Failed("seek"))?;
    let mut stored = Vec::new();
    file.read_to_end(&mut stored)
        .map_err(|_| StoreError::Failed("read-back"))?;
    if stored != bytes {
        return Err(StoreError::Failed("read-back-mismatch"));
    }
    sync_parent(&path)?;
    Ok(())
}

pub fn read_file(root: &Path, key: &str) -> Result<Vec<u8>, StoreError> {
    artifact::storage_key(key).map_err(|RejectedKey| StoreError::Rejected)?;
    linux_gate()?;
    let path = confined_path(root, key)?;
    read_regular(&path)
}

/// Promote a staged object onto its digest path without replacing an existing blob.
pub fn publish_digest(
    root: &Path,
    staging: &str,
    blob: &str,
    expect_sha: &[u8],
    expect_len: u64,
) -> Result<(), StoreError> {
    artifact::storage_key(staging).map_err(|RejectedKey| StoreError::Rejected)?;
    artifact::storage_key(blob).map_err(|RejectedKey| StoreError::Rejected)?;
    linux_gate()?;
    let source = confined_path(root, staging)?;
    let dest = confined_path(root, blob)?;
    let bytes = read_regular(&source)?;
    if bytes.len() as u64 != expect_len || !digest_matches(&bytes, expect_sha) {
        return Err(StoreError::Mismatch);
    }
    ensure_parent(root, &dest)?;
    match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(StoreError::Rejected);
        }
        Ok(_) => {
            let existing = read_regular(&dest)?;
            if existing.len() as u64 != expect_len || !digest_matches(&existing, expect_sha) {
                return Err(StoreError::Mismatch);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::hard_link(&source, &dest).map_err(|_| StoreError::Failed("link"))?;
            let linked = read_regular(&dest)?;
            if linked != bytes {
                return Err(StoreError::Mismatch);
            }
            sync_parent(&dest)?;
        }
        Err(_) => return Err(StoreError::Failed("dest-metadata")),
    }
    Ok(())
}

pub fn read_digest(
    root: &Path,
    blob: &str,
    expect_sha: &[u8],
    expect_len: u64,
) -> Result<Vec<u8>, StoreError> {
    artifact::storage_key(blob).map_err(|RejectedKey| StoreError::Rejected)?;
    linux_gate()?;
    let path = confined_path(root, blob)?;
    let bytes = read_regular(&path)?;
    if bytes.len() as u64 != expect_len || !digest_matches(&bytes, expect_sha) {
        return Err(StoreError::Mismatch);
    }
    Ok(bytes)
}

fn digest_matches(bytes: &[u8], expect: &[u8]) -> bool {
    let digest = Sha256::digest(bytes);
    digest.len() == expect.len() && subtle::ConstantTimeEq::ct_eq(digest.as_slice(), expect).into()
}

fn linux_gate() -> Result<(), StoreError> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err(StoreError::Unverified)
    }
}

fn confined_path(root: &Path, key: &str) -> Result<PathBuf, StoreError> {
    if !root.is_absolute() {
        return Err(StoreError::Rejected);
    }
    let root_meta = fs::symlink_metadata(root).map_err(|_| StoreError::Failed("root-metadata"))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(StoreError::Rejected);
    }
    let mut full = root.to_path_buf();
    for segment in key.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('/')
            || segment.contains('\\')
            || Path::new(segment).is_absolute()
        {
            return Err(StoreError::Rejected);
        }
        full.push(segment);
    }
    if full
        .components()
        .any(|component| component == Component::ParentDir)
        || !full.starts_with(root)
    {
        return Err(StoreError::Rejected);
    }
    Ok(full)
}

fn ensure_parent(root: &Path, full: &Path) -> Result<(), StoreError> {
    let mut current = root.to_path_buf();
    let relative = full.strip_prefix(root).map_err(|_| StoreError::Rejected)?;
    let mut parts: Vec<_> = relative.components().collect();
    if parts.is_empty() {
        return Err(StoreError::Rejected);
    }
    parts.pop();
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(StoreError::Rejected);
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(StoreError::Rejected);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|_| StoreError::Failed("mkdir"))?;
                let created =
                    fs::symlink_metadata(&current).map_err(|_| StoreError::Failed("mkdir-meta"))?;
                if created.file_type().is_symlink() || !created.is_dir() {
                    return Err(StoreError::Rejected);
                }
            }
            Err(_) => return Err(StoreError::Failed("parent-metadata")),
        }
        if !current.starts_with(root) {
            return Err(StoreError::Rejected);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn create_exclusive(path: &Path) -> Result<File, StoreError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if fs::symlink_metadata(path).is_ok() {
        return Err(StoreError::Exists);
    }
    let file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                StoreError::Exists
            } else {
                StoreError::Failed("create")
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|_| StoreError::Failed("create-meta"))?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.nlink() != 1 {
        return Err(StoreError::Rejected);
    }
    Ok(file)
}

#[cfg(not(target_os = "linux"))]
fn create_exclusive(_path: &Path) -> Result<File, StoreError> {
    Err(StoreError::Unverified)
}

#[cfg(target_os = "linux")]
fn read_regular(path: &Path) -> Result<Vec<u8>, StoreError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let meta = fs::symlink_metadata(path).map_err(|_| StoreError::Failed("read-meta"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(StoreError::Rejected);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|_| StoreError::Failed("open"))?;
    let opened = file
        .metadata()
        .map_err(|_| StoreError::Failed("open-meta"))?;
    if !opened.is_file() || opened.file_type().is_symlink() || opened.nlink() == 0 {
        return Err(StoreError::Rejected);
    }
    if opened.len() > MAX_BLOB_BYTES {
        return Err(StoreError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| StoreError::Failed("read"))?;
    Ok(bytes)
}

#[cfg(not(target_os = "linux"))]
fn read_regular(_path: &Path) -> Result<Vec<u8>, StoreError> {
    Err(StoreError::Unverified)
}

#[cfg(target_os = "linux")]
fn sync_parent(path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    let Some(parent) = path.parent() else {
        return Err(StoreError::Rejected);
    };
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_DIRECTORY)
        .open(parent)
        .map_err(|_| StoreError::Failed("sync-dir"))?;
    dir.sync_all()
        .map_err(|_| StoreError::Failed("sync-dir-data"))?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn sync_parent(_path: &Path) -> Result<(), StoreError> {
    Err(StoreError::Unverified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn root() -> PathBuf {
        let path = std::env::temp_dir().join(format!("aw-store-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn parent_and_absolute_keys_do_not_escape() {
        let base = std::env::temp_dir().join(format!("aw-escape-{}", uuid::Uuid::new_v4()));
        let dir = base.join("root");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            write_new(&dir, "../escaped", b"nope"),
            Err(StoreError::Rejected)
        );
        assert_eq!(
            write_new(&dir, "/tmp/aw-absolute-escape", b"nope"),
            Err(StoreError::Rejected)
        );
        assert!(!base.join("escaped").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlink_component_is_not_followed() {
        let dir = root();
        let outside = std::env::temp_dir().join(format!("aw-outside-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("staging")).unwrap();
        let error = write_new(&dir, "staging/file.part", b"bytes").unwrap_err();
        assert_eq!(error, StoreError::Rejected);
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn publish_keeps_bytes_private_until_digest_matches() {
        let dir = root();
        let workspace = uuid::Uuid::nil();
        let upload = uuid::Uuid::from_u128(7);
        let key = staging_key(workspace, upload);
        write_new(&dir, &key, b"payload").unwrap();
        let digest = Sha256::digest(b"payload");
        let blob = blob_key(workspace, &hex(&digest)).unwrap();
        assert_eq!(
            publish_digest(&dir, &key, &blob, &Sha256::digest(b"other"), 7),
            Err(StoreError::Mismatch)
        );
        assert!(read_digest(&dir, &blob, &digest, 7).is_err());
        publish_digest(&dir, &key, &blob, &digest, 7).unwrap();
        assert_eq!(read_digest(&dir, &blob, &digest, 7).unwrap(), b"payload");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
