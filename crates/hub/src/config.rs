use std::{env, net::SocketAddr};

use aw_persistence::DatabaseOptions;

pub const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
pub const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";

pub enum Config {
    Serve {
        listen: SocketAddr,
        db: DatabaseOptions,
    },
    Migrate {
        db: DatabaseOptions,
    },
}

impl Config {
    pub fn load() -> Result<Self, &'static str> {
        for (key, _) in env::vars_os() {
            let key = key.to_string_lossy();
            if key.to_ascii_uppercase().starts_with("AW_HUB_")
                && !matches!(key.as_ref(), RUNTIME_DSN | MIGRATION_DSN | LISTEN_ADDR)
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
        // Direct HTTP is confined to local or private ingress. The ingress terminates HTTPS.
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
        })
    }
}

fn database(variable: &str) -> Result<DatabaseOptions, &'static str> {
    let invalid = match variable {
        RUNTIME_DSN => "missing or invalid AW_HUB_DATABASE_URL",
        _ => "missing or invalid AW_HUB_MIGRATION_DATABASE_URL",
    };
    let value = env::var(variable).map_err(|_| invalid)?;
    DatabaseOptions::parse(&value).map_err(|_| invalid)
}
