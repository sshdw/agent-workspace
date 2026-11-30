//! Bounded credential primitives. Account lookup, issuance and rotation belong to Identity.

use std::{
    fmt,
    sync::atomic::{AtomicUsize, Ordering},
};

use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use cookie::{Cookie, SameSite};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const PASSWORD_MEMORY_KIB: u32 = 65_536;
const PASSWORD_ITERATIONS: u32 = 3;
const PASSWORD_LANES: u32 = 1;
const SALT_BYTES: usize = 16;
const PROOF_BYTES: usize = 32;
const MAX_PHC_BYTES: usize = 256;
const MAX_PASSWORD_JOBS: usize = 2;
static ACTIVE_PASSWORD_JOBS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialError {
    InvalidPassword,
    InvalidPasswordRecord,
    InvalidProof,
    Unavailable,
}

fn validate_passphrase(password: &str) -> Result<(), CredentialError> {
    if password.len() <= 512 && (15..=128).contains(&password.chars().count()) {
        Ok(())
    } else {
        Err(CredentialError::InvalidPassword)
    }
}

fn argon2id() -> Result<Argon2<'static>, CredentialError> {
    let params = Params::new(
        PASSWORD_MEMORY_KIB,
        PASSWORD_ITERATIONS,
        PASSWORD_LANES,
        Some(PROOF_BYTES),
    )
    .map_err(|_| CredentialError::Unavailable)?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

struct PasswordJob;

impl PasswordJob {
    fn acquire() -> Result<Self, CredentialError> {
        ACTIVE_PASSWORD_JOBS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                (active < MAX_PASSWORD_JOBS).then_some(active + 1)
            })
            .map_err(|_| CredentialError::Unavailable)?;
        Ok(Self)
    }
}

impl Drop for PasswordJob {
    fn drop(&mut self) {
        ACTIVE_PASSWORD_JOBS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A PHC-format password verifier. Use `as_storage_str` only at the storage boundary.
pub struct PasswordRecord(String);

impl fmt::Debug for PasswordRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PasswordRecord([redacted])")
    }
}

impl PasswordRecord {
    /// Hash on a blocking worker. Up to two password jobs may run in the process.
    pub fn hash(password: &str) -> Result<Self, CredentialError> {
        validate_passphrase(password)?;
        let _job = PasswordJob::acquire()?;
        let mut salt = [0; SALT_BYTES];
        getrandom::fill(&mut salt).map_err(|_| CredentialError::Unavailable)?;
        let hash = argon2id()?
            .hash_password_with_salt(password.as_bytes(), &salt)
            .map_err(|_| CredentialError::Unavailable)?;
        Ok(Self(hash.to_string()))
    }

    pub fn from_storage(encoded: &str) -> Result<Self, CredentialError> {
        parse_password_record(encoded)?;
        Ok(Self(encoded.to_owned()))
    }

    pub fn as_storage_str(&self) -> &str {
        &self.0
    }

    /// Verify on a blocking worker. Identity must apply the same work to unknown accounts.
    pub fn verify(&self, password: &str) -> Result<bool, CredentialError> {
        validate_passphrase(password)?;
        let hash = parse_password_record(&self.0)?;
        let _job = PasswordJob::acquire()?;
        match argon2id()?.verify_password(password.as_bytes(), &hash) {
            Ok(()) => Ok(true),
            Err(argon2::password_hash::Error::PasswordInvalid) => Ok(false),
            Err(_) => Err(CredentialError::Unavailable),
        }
    }
}

fn parse_password_record(encoded: &str) -> Result<PasswordHash, CredentialError> {
    if encoded.len() > MAX_PHC_BYTES {
        return Err(CredentialError::InvalidPasswordRecord);
    }
    let hash = PasswordHash::new(encoded).map_err(|_| CredentialError::InvalidPasswordRecord)?;
    // Authorize the entire stored profile before the verifier can allocate from its parameters.
    if hash.algorithm.as_str() != "argon2id"
        || hash.version != Some(19)
        || hash.params.iter().count() != 3
        || hash.params.get_decimal("m") != Some(PASSWORD_MEMORY_KIB)
        || hash.params.get_decimal("t") != Some(PASSWORD_ITERATIONS)
        || hash.params.get_decimal("p") != Some(PASSWORD_LANES)
        || !hash
            .salt
            .as_ref()
            .is_some_and(|salt| salt.len() == SALT_BYTES)
        || !hash
            .hash
            .as_ref()
            .is_some_and(|hash| hash.len() == PROOF_BYTES)
    {
        return Err(CredentialError::InvalidPasswordRecord);
    }
    Ok(hash)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialKind {
    WebSession,
    Bearer,
    Invitation,
}

impl CredentialKind {
    fn digest_domain(self) -> &'static [u8] {
        match self {
            Self::WebSession => b"aw/web-session/v1\0",
            Self::Bearer => b"aw/bearer/v1\0",
            Self::Invitation => b"aw/invitation/v1\0",
        }
    }
}

/// An opaque proof generated from 32 operating-system CSPRNG bytes.
pub struct OpaqueProof {
    kind: CredentialKind,
    bytes: [u8; PROOF_BYTES],
}

impl fmt::Debug for OpaqueProof {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OpaqueProof([redacted])")
    }
}

impl OpaqueProof {
    pub fn generate(kind: CredentialKind) -> Result<Self, CredentialError> {
        let mut bytes = [0; PROOF_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| CredentialError::Unavailable)?;
        Ok(Self { kind, bytes })
    }

    pub fn parse(kind: CredentialKind, encoded: &str) -> Result<Self, CredentialError> {
        if encoded.len() != PROOF_BYTES * 2 {
            return Err(CredentialError::InvalidProof);
        }
        let mut bytes = [0; PROOF_BYTES];
        for (byte, pair) in bytes.iter_mut().zip(encoded.as_bytes().chunks_exact(2)) {
            *byte = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
        }
        Ok(Self { kind, bytes })
    }

    /// Encode only at the authorized delivery boundary.
    pub fn encode(&self) -> String {
        let hex = b"0123456789abcdef";
        let mut encoded = String::with_capacity(PROOF_BYTES * 2);
        for byte in self.bytes {
            encoded.push(char::from(hex[usize::from(byte >> 4)]));
            encoded.push(char::from(hex[usize::from(byte & 0x0f)]));
        }
        encoded
    }

    pub fn digest(&self) -> CredentialDigest {
        let mut sha = Sha256::new();
        sha.update(self.kind.digest_domain());
        sha.update(self.bytes);
        CredentialDigest(sha.finalize().into())
    }

    /// Render only at the authorized session cookie delivery boundary.
    pub fn web_session_cookie(&self) -> Result<String, CredentialError> {
        if self.kind != CredentialKind::WebSession {
            return Err(CredentialError::InvalidProof);
        }
        Ok(Cookie::build(("__Host-aw_session", self.encode()))
            .secure(true)
            .http_only(true)
            .same_site(SameSite::Lax)
            .path("/")
            .build()
            .to_string())
    }
}

fn hex_nibble(byte: u8) -> Result<u8, CredentialError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(CredentialError::InvalidProof),
    }
}

pub struct CredentialDigest([u8; PROOF_BYTES]);

impl fmt::Debug for CredentialDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CredentialDigest([redacted])")
    }
}

impl CredentialDigest {
    pub fn from_storage(bytes: [u8; PROOF_BYTES]) -> Self {
        Self(bytes)
    }

    pub fn as_storage_bytes(&self) -> &[u8; PROOF_BYTES] {
        &self.0
    }

    pub fn matches(&self, proof: &OpaqueProof) -> bool {
        bool::from(self.0.ct_eq(&proof.digest().0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_jobs_reject_overload_and_release_capacity() {
        let first = PasswordJob::acquire().unwrap();
        let second = PasswordJob::acquire().unwrap();
        assert!(matches!(
            PasswordJob::acquire(),
            Err(CredentialError::Unavailable)
        ));
        drop(first);
        assert!(PasswordJob::acquire().is_ok());
        drop(second);
    }
}
