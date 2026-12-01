use std::{
    env,
    net::SocketAddr,
    path::{Component, PathBuf},
};

use aw_persistence::DatabaseOptions;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
pub const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const BOOTSTRAP_DIGEST: &str = "AW_HUB_BOOTSTRAP_SECRET_DIGEST";
const TRUSTED_ORIGIN: &str = "AW_HUB_TRUSTED_ORIGIN";
const CSRF_HMAC_KEY: &str = "AW_HUB_CSRF_HMAC_KEY";
const DEPLOYMENT_INCARNATION: &str = "AW_HUB_DEPLOYMENT_INCARNATION";
const ARTIFACT_ROOT: &str = "AW_HUB_ARTIFACT_ROOT";

const ALLOWED: &[&str] = &[
    RUNTIME_DSN,
    MIGRATION_DSN,
    LISTEN_ADDR,
    BOOTSTRAP_DIGEST,
    TRUSTED_ORIGIN,
    CSRF_HMAC_KEY,
    DEPLOYMENT_INCARNATION,
    ARTIFACT_ROOT,
];

pub enum Config {
    Serve {
        listen: SocketAddr,
        db: DatabaseOptions,
        identity: IdentitySettings,
        artifact_root: Option<PathBuf>,
    },
    Migrate {
        db: DatabaseOptions,
    },
}

#[derive(Clone)]
pub enum IdentitySettings {
    Disabled,
    Enabled(EnabledIdentity),
}

#[derive(Clone)]
pub struct EnabledIdentity {
    bootstrap_digest: [u8; 32],
    trusted_origin: String,
    csrf_hmac_key: [u8; 32],
    pub deployment_incarnation: Uuid,
}

impl std::fmt::Debug for IdentitySettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => formatter.write_str("IdentitySettings::Disabled"),
            Self::Enabled(_) => formatter.write_str("IdentitySettings::Enabled([redacted])"),
        }
    }
}

impl IdentitySettings {
    pub fn trusted_origin(&self) -> Option<&str> {
        match self {
            Self::Enabled(enabled) => Some(enabled.trusted_origin.as_str()),
            Self::Disabled => None,
        }
    }

    pub fn incarnation(&self) -> Option<Uuid> {
        match self {
            Self::Enabled(enabled) => Some(enabled.deployment_incarnation),
            Self::Disabled => None,
        }
    }

    pub fn bootstrap_matches(&self, secret: &str) -> bool {
        let Self::Enabled(enabled) = self else {
            return false;
        };
        let mut sha = Sha256::new();
        sha.update(b"aw/bootstrap/v1\0");
        sha.update(secret.as_bytes());
        let digest: [u8; 32] = sha.finalize().into();
        bool::from(digest.ct_eq(&enabled.bootstrap_digest))
    }

    pub fn csrf_proof(
        &self,
        cookie_proof_hex: &str,
        session_id: Uuid,
    ) -> Result<String, &'static str> {
        let Self::Enabled(enabled) = self else {
            return Err("identity is not configured");
        };
        use hmac::{Hmac, KeyInit, Mac};
        type HmacSha256 = Hmac<sha2::Sha256>;
        let mut mac = HmacSha256::new_from_slice(&enabled.csrf_hmac_key)
            .map_err(|_| "identity is not configured")?;
        mac.update(b"aw/csrf/v1\0");
        mac.update(cookie_proof_hex.as_bytes());
        mac.update(session_id.as_bytes());
        Ok(hex_lower(&mac.finalize().into_bytes()))
    }

    /// Purpose-separated key for event cursors. It is not a CSRF proof.
    pub fn event_cursor_key(&self) -> Result<[u8; 32], &'static str> {
        let Self::Enabled(enabled) = self else {
            return Err("identity is not configured");
        };
        let mut sha = Sha256::new();
        sha.update(b"aw/event-cursor-key/v1\0");
        sha.update(enabled.csrf_hmac_key);
        Ok(sha.finalize().into())
    }

    pub fn csrf_matches(&self, cookie_proof_hex: &str, session_id: Uuid, presented: &str) -> bool {
        let Ok(expected) = self.csrf_proof(cookie_proof_hex, session_id) else {
            return false;
        };
        expected.len() == presented.len()
            && bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
    }
}

impl Config {
    pub fn load() -> Result<Self, &'static str> {
        for (key, _) in env::vars_os() {
            let key = key.to_string_lossy();
            if key.to_ascii_uppercase().starts_with("AW_HUB_")
                && !ALLOWED.iter().any(|allowed| *allowed == key.as_ref())
            {
                return Err("unrecognized Hub environment setting");
            }
        }
        if let (Some(runtime), Some(migration)) =
            (env::var_os(RUNTIME_DSN), env::var_os(MIGRATION_DSN))
            && runtime == migration
        {
            return Err("runtime and migration connections must use distinct identities");
        }
        let mut args = env::args_os().skip(1);
        let mode = args.next();
        if args.next().is_some() {
            return Err("usage: aw-hub [serve|migrate]");
        }
        match (mode.as_ref(), mode.as_deref().and_then(|arg| arg.to_str())) {
            (None, _) | (_, Some("serve")) => Self::serve(),
            (_, Some("migrate")) => Ok(Self::Migrate {
                db: database(MIGRATION_DSN)?,
            }),
            _ => Err("usage: aw-hub [serve|migrate]"),
        }
    }

    fn serve() -> Result<Self, &'static str> {
        let listen = match env::var(LISTEN_ADDR) {
            Ok(value) => value.parse().map_err(|_| "invalid AW_HUB_LISTEN_ADDR")?,
            Err(env::VarError::NotPresent) => SocketAddr::from(([127, 0, 0, 1], 8080)),
            Err(env::VarError::NotUnicode(_)) => return Err("invalid AW_HUB_LISTEN_ADDR"),
        };
        let private = match listen.ip() {
            std::net::IpAddr::V4(ip) => {
                let [first, second, ..] = ip.octets();
                ip.is_loopback()
                    || ip.is_private()
                    || (first == 100 && (64..=127).contains(&second))
            }
            std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
        };
        if !private {
            return Err("AW_HUB_LISTEN_ADDR must select a loopback or private interface");
        }
        Ok(Self::Serve {
            listen,
            db: database(RUNTIME_DSN)?,
            identity: IdentitySettings::load()?,
            artifact_root: artifact_root()?,
        })
    }
}

fn artifact_root() -> Result<Option<PathBuf>, &'static str> {
    let value = match env::var(ARTIFACT_ROOT) {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(env::VarError::NotUnicode(_)) => return Err("invalid AW_HUB_ARTIFACT_ROOT"),
    };
    let path = PathBuf::from(&value);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
        || value.contains('\0')
    {
        return Err("invalid AW_HUB_ARTIFACT_ROOT");
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "invalid AW_HUB_ARTIFACT_ROOT")?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("invalid AW_HUB_ARTIFACT_ROOT");
    }
    Ok(Some(path))
}

impl IdentitySettings {
    fn load() -> Result<Self, &'static str> {
        let digest = env::var_os(BOOTSTRAP_DIGEST);
        let origin = env::var_os(TRUSTED_ORIGIN);
        let hmac = env::var_os(CSRF_HMAC_KEY);
        let incarnation = env::var_os(DEPLOYMENT_INCARNATION);
        let present = [
            digest.is_some(),
            origin.is_some(),
            hmac.is_some(),
            incarnation.is_some(),
        ];
        if present.iter().all(|flag| !*flag) {
            return Ok(Self::Disabled);
        }
        if present.iter().any(|flag| !*flag) {
            return Err("missing Hub identity environment setting");
        }
        Ok(Self::Enabled(EnabledIdentity {
            bootstrap_digest: parse_hex32(
                &env::var(BOOTSTRAP_DIGEST)
                    .map_err(|_| "invalid AW_HUB_BOOTSTRAP_SECRET_DIGEST")?,
            )
            .ok_or("invalid AW_HUB_BOOTSTRAP_SECRET_DIGEST")?,
            trusted_origin: parse_origin(
                &env::var(TRUSTED_ORIGIN).map_err(|_| "invalid AW_HUB_TRUSTED_ORIGIN")?,
            )
            .ok_or("invalid AW_HUB_TRUSTED_ORIGIN")?,
            csrf_hmac_key: parse_hex32(
                &env::var(CSRF_HMAC_KEY).map_err(|_| "invalid AW_HUB_CSRF_HMAC_KEY")?,
            )
            .ok_or("invalid AW_HUB_CSRF_HMAC_KEY")?,
            deployment_incarnation: parse_uuid(
                &env::var(DEPLOYMENT_INCARNATION)
                    .map_err(|_| "invalid AW_HUB_DEPLOYMENT_INCARNATION")?,
            )
            .ok_or("invalid AW_HUB_DEPLOYMENT_INCARNATION")?,
        }))
    }
}

fn parse_hex32(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        *byte = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

fn parse_origin(value: &str) -> Option<String> {
    if value.len() > 2048 || value.is_empty() || value.chars().any(char::is_whitespace) {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) || !matches!(scheme, "http" | "https")
    {
        return None;
    }
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => {
            if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let parsed: u16 = port.parse().ok()?;
            if parsed == 0 {
                return None;
            }
            (host, Some(parsed))
        }
        None => (rest, None),
    };
    if host.is_empty() || host.starts_with('[') && !host.ends_with(']') {
        return None;
    }
    let origin = match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    };
    (origin == value).then_some(origin)
}

fn parse_uuid(value: &str) -> Option<Uuid> {
    let parsed = Uuid::parse_str(value).ok()?;
    (parsed.to_string() == value).then_some(parsed)
}

fn database(variable: &str) -> Result<DatabaseOptions, &'static str> {
    let invalid = match variable {
        RUNTIME_DSN => "missing or invalid AW_HUB_DATABASE_URL",
        _ => "missing or invalid AW_HUB_MIGRATION_DATABASE_URL",
    };
    let value = env::var(variable).map_err(|_| invalid)?;
    DatabaseOptions::parse(&value).map_err(|_| invalid)
}
