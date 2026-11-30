//! PostgreSQL adapters and credential storage primitives.

pub mod credential;

use std::{net::IpAddr, sync::OnceLock, time::Duration};

use aw_application::{RuntimeReadiness, Unavailable};
use reqwest::Url;
use sqlx::{
    AssertSqlSafe, ConnectOptions, Connection, Executor, PgPool, SqlSafeStr,
    migrate::{Migration, MigrationType, Migrator},
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};
use tokio::time::timeout;

const DDL: &str = include_str!("../migrations/0001_foundation.sql");
const LEDGER: &str = "public._sqlx_migrations";
const POSTGRES_VERSION: &str = "180007";
const READINESS_TIMEOUT: Duration = Duration::from_secs(2);
const MIGRATION_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidDatabaseOptions;

pub struct DatabaseOptions(PgConnectOptions);

impl DatabaseOptions {
    /// Require an explicit TCP target and credentials. Only local fixtures can disable TLS.
    pub fn parse(raw: &str) -> Result<Self, InvalidDatabaseOptions> {
        if raw.len() > 4_096 || raw.chars().any(char::is_whitespace) || raw.contains("%00") {
            return Err(InvalidDatabaseOptions);
        }
        // SQLx fills omitted connection fields from libpq environment variables.
        const AMBIENT: &[&str] = &[
            "PGAPPNAME",
            "PGDATABASE",
            "PGHOST",
            "PGHOSTADDR",
            "PGOPTIONS",
            "PGPASSWORD",
            "PGPORT",
            "PGSSLCERT",
            "PGSSLKEY",
            "PGSSLMODE",
            "PGSSLROOTCERT",
            "PGUSER",
        ];
        if AMBIENT.iter().any(|key| std::env::var_os(key).is_some()) {
            return Err(InvalidDatabaseOptions);
        }
        let url = Url::parse(raw).map_err(|_| InvalidDatabaseOptions)?;
        if !matches!(url.scheme(), "postgres" | "postgresql")
            || url.host_str().is_none()
            || url.username().is_empty()
            || url.password().is_none_or(str::is_empty)
            || url.fragment().is_some()
            || url.port() == Some(0)
        {
            return Err(InvalidDatabaseOptions);
        }
        let db = url.path().strip_prefix('/').ok_or(InvalidDatabaseOptions)?;
        if db.is_empty() || db.contains('/') {
            return Err(InvalidDatabaseOptions);
        }

        let mut ssl_mode = None;
        let mut root_certificate = false;
        for (key, value) in url.query_pairs() {
            match (key.as_ref(), value.as_ref()) {
                ("sslmode", "verify-full") if ssl_mode.is_none() => {
                    ssl_mode = Some(PgSslMode::VerifyFull);
                }
                ("sslmode", "disable") if ssl_mode.is_none() => {
                    ssl_mode = Some(PgSslMode::Disable);
                }
                ("sslrootcert", path) if !root_certificate && !path.is_empty() => {
                    root_certificate = true;
                }
                _ => return Err(InvalidDatabaseOptions),
            }
        }

        let options = PgConnectOptions::from_url(&url).map_err(|_| InvalidDatabaseOptions)?;
        let mode = ssl_mode.unwrap_or(PgSslMode::VerifyFull);
        let loopback = options
            .get_host()
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
        if options.get_socket().is_some()
            || (matches!(mode, PgSslMode::Disable) && (!loopback || root_certificate))
        {
            return Err(InvalidDatabaseOptions);
        }
        Ok(Self(
            options
                .ssl_mode(mode)
                .disable_statement_logging()
                .options([("search_path", "pg_catalog,pg_temp")]),
        ))
    }
}

static MIGRATOR: OnceLock<Migrator> = OnceLock::new();

fn migrator() -> &'static Migrator {
    MIGRATOR.get_or_init(|| {
        // SQLx hashes raw SQL. Preserve a single checksum under LF and CRLF checkouts.
        let mut migrator = Migrator::with_migrations(vec![foundation_migration(DDL)]);
        migrator.dangerous_set_table_name(LEDGER);
        migrator
    })
}

fn foundation_migration(ddl: &str) -> Migration {
    Migration::new(
        1,
        "foundation".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationError {
    Unavailable,
    Incompatible,
    ApplyFailed,
    TimedOut,
}

/// Run forward-only migrations under the operator's dedicated migration identity.
pub async fn migrate(options: DatabaseOptions) -> Result<(), MigrationError> {
    timeout(MIGRATION_TIMEOUT, async {
        // A dedicated connection releases its session lock on error or cancellation.
        let mut connection = options
            .0
            .application_name("aw-hub-migration")
            .options([("statement_timeout", "55s")])
            .connect()
            .await
            .map_err(|_| MigrationError::Unavailable)?;
        let version: String = sqlx::query_scalar("SHOW server_version_num")
            .fetch_one(&mut connection)
            .await
            .map_err(|_| MigrationError::Unavailable)?;
        if version != POSTGRES_VERSION {
            return Err(MigrationError::Incompatible);
        }
        migrator()
            .run(&mut connection)
            .await
            .map_err(|error| match error {
                sqlx::migrate::MigrateError::Dirty(_)
                | sqlx::migrate::MigrateError::VersionMissing(_)
                | sqlx::migrate::MigrateError::VersionMismatch(_) => MigrationError::Incompatible,
                _ => MigrationError::ApplyFailed,
            })?;
        if !schema_is_current(&mut connection).await.unwrap_or(false) {
            return Err(MigrationError::Incompatible);
        }
        connection
            .close()
            .await
            .map_err(|_| MigrationError::Unavailable)
    })
    .await
    .map_err(|_| MigrationError::TimedOut)?
}

fn names_in_ddl(prefix: &str) -> impl Iterator<Item = &'static str> {
    DDL.lines().filter_map(move |line| {
        line.strip_prefix(prefix)
            .and_then(|declaration| declaration.split_ascii_whitespace().next())
    })
}

async fn schema_is_current<'c>(
    connection: impl Executor<'c, Database = sqlx::Postgres>,
) -> Result<bool, sqlx::Error> {
    let foundation = migrator()
        .iter()
        .next()
        .expect("embedded foundation migration");
    let tables: Vec<_> = names_in_ddl("CREATE TABLE aw.").collect();
    let domains: Vec<_> = names_in_ddl("CREATE DOMAIN aw.").collect();
    let indexes: Vec<_> = names_in_ddl("CREATE INDEX ")
        .chain(names_in_ddl("CREATE UNIQUE INDEX "))
        .collect();
    sqlx::query_scalar(
        "SELECT current_setting('server_version_num') = $1
            AND pg_catalog.has_schema_privilege('aw', 'USAGE')
            AND (SELECT count(*) = 1
                    AND bool_and(version = $2 AND success AND checksum = $3)
                 FROM public._sqlx_migrations)
            AND NOT EXISTS (
                SELECT unnest($4::text[])
                EXCEPT SELECT c.relname::text
                FROM pg_catalog.pg_class c
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                WHERE n.nspname = 'aw' AND c.relkind = 'r'
            )
            AND NOT EXISTS (
                SELECT unnest($5::text[])
                EXCEPT SELECT t.typname::text
                FROM pg_catalog.pg_type t
                JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
                WHERE n.nspname = 'aw' AND t.typtype = 'd'
            )
            AND NOT EXISTS (
                SELECT unnest($6::text[])
                EXCEPT SELECT c.relname::text
                FROM pg_catalog.pg_class c
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
                WHERE n.nspname = 'aw' AND c.relkind = 'i' AND i.indisvalid
            )",
    )
    .bind(POSTGRES_VERSION)
    .bind(foundation.version)
    .bind(foundation.checksum.as_ref())
    .bind(tables)
    .bind(domains)
    .bind(indexes)
    .fetch_one(connection)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_ddl_and_migration_checksum_are_checkout_independent() {
        let fixture = include_str!("../../../docs/03-contracts/postgresql/schema.sql");
        let canonical = fixture.replace("\r\n", "\n");
        let windows = canonical.replace('\n', "\r\n");
        assert_eq!(DDL.replace("\r\n", "\n"), canonical);
        assert_eq!(
            foundation_migration(&canonical).checksum,
            foundation_migration(&windows).checksum,
        );
        let checksum: String = migrator()
            .iter()
            .next()
            .unwrap()
            .checksum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            checksum,
            "315a047a5fa2908f011e54b475b609d6800b5e1c01a0aa2d5430786e6e669134b82b16316231fca09ced56a30a98b4ec"
        );
    }
}

#[derive(Clone)]
pub struct PostgresReadiness(PgPool);

impl PostgresReadiness {
    pub fn new(options: DatabaseOptions) -> Self {
        let options = options
            .0
            .application_name("aw-hub-runtime")
            .options([("statement_timeout", "1500ms"), ("lock_timeout", "1000ms")]);
        Self(
            PgPoolOptions::new()
                .max_connections(4)
                .acquire_timeout(READINESS_TIMEOUT)
                .connect_lazy_with(options),
        )
    }
}

impl RuntimeReadiness for PostgresReadiness {
    async fn check(&self) -> Result<(), Unavailable> {
        timeout(READINESS_TIMEOUT, async {
            let mut connection = self.0.acquire().await.map_err(|_| Unavailable)?;
            if !schema_is_current(&mut *connection)
                .await
                .map_err(|_| Unavailable)?
            {
                return Err(Unavailable);
            }
            let runtime_role: bool = sqlx::query_scalar(
                "SELECT NOT pg_catalog.has_schema_privilege('aw', 'CREATE')
                    AND NOT pg_catalog.has_table_privilege(
                        'public._sqlx_migrations', 'INSERT, UPDATE, DELETE, TRUNCATE, TRIGGER'
                    )
                    AND NOT rolcreaterole AND NOT rolcreatedb AND NOT rolsuper AND NOT rolbypassrls
                 FROM pg_catalog.pg_roles WHERE rolname = current_user",
            )
            .fetch_one(&mut *connection)
            .await
            .map_err(|_| Unavailable)?;
            if runtime_role {
                Ok(())
            } else {
                Err(Unavailable)
            }
        })
        .await
        .map_err(|_| Unavailable)?
    }
}
