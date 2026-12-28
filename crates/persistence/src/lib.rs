//! PostgreSQL adapters and credential storage primitives.

pub mod artifact;
pub mod credential;
pub mod git;
pub mod identity;
pub mod knowledge;
pub mod local_store;
mod mutate;
pub mod outbox;
pub mod quota;
pub mod resource;
pub mod review;
pub mod task;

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
const USAGE_DDL: &str = include_str!("../migrations/0007_usage.sql");
const GIT_REVIEWS_DDL: &str = include_str!("../migrations/0008_git_reviews.sql");
const FOLDERS_CREATED_AT_DDL: &str = include_str!("../migrations/0009_folders_created_at.sql");
const PROJECT_LINKS_DDL: &str =
    include_str!("../migrations/0010_project_description_repository_links.sql");
const SERVICE_AUTHORITY_DDL: &str = include_str!("../migrations/0011_agent_service_authority.sql");
const AUDIT_DLQ_RECOVERY_DDL: &str = include_str!("../migrations/0012_audit_dlq_recovery.sql");
const LEDGER: &str = "public._sqlx_migrations";
const POSTGRES_VERSION: &str = "180007";
const READINESS_TIMEOUT: Duration = Duration::from_secs(2);
const MIGRATION_TIMEOUT: Duration = Duration::from_secs(60);

// Digest of the catalog projection below after applying the canonical migration to a
// disposable PostgreSQL 18.7 database with these same deparser settings.
const FOUNDATION_CATALOG_SHA256: &str =
    "9ec927d2101358906a7df23d6286c2a4ece53578687a15e570e4e9855fac6abb";
const CATALOG_SETTINGS: [(&str, &str); 5] = [
    ("search_path", "pg_catalog,pg_temp"),
    ("quote_all_identifiers", "off"),
    ("standard_conforming_strings", "on"),
    ("DateStyle", "ISO,YMD"),
    ("IntervalStyle", "postgres"),
];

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
                .options(CATALOG_SETTINGS),
        ))
    }
}

static MIGRATOR: OnceLock<Migrator> = OnceLock::new();

fn migrator() -> &'static Migrator {
    MIGRATOR.get_or_init(|| {
        // SQLx hashes raw SQL. Preserve a single checksum under LF and CRLF checkouts.
        let mut migrator = Migrator::with_migrations(vec![
            foundation_migration(DDL),
            usage_migration(USAGE_DDL),
            git_reviews_migration(GIT_REVIEWS_DDL),
            folders_created_at_migration(FOLDERS_CREATED_AT_DDL),
            project_links_migration(PROJECT_LINKS_DDL),
            service_authority_migration(SERVICE_AUTHORITY_DDL),
            audit_dlq_recovery_migration(AUDIT_DLQ_RECOVERY_DDL),
        ]);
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

fn usage_migration(ddl: &str) -> Migration {
    Migration::new(
        7,
        "usage".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

fn git_reviews_migration(ddl: &str) -> Migration {
    Migration::new(
        8,
        "git reviews".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

fn folders_created_at_migration(ddl: &str) -> Migration {
    Migration::new(
        9,
        "folders created at".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

fn project_links_migration(ddl: &str) -> Migration {
    Migration::new(
        10,
        "project description repository links".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

fn service_authority_migration(ddl: &str) -> Migration {
    Migration::new(
        11,
        "agent service authority".into(),
        MigrationType::Simple,
        AssertSqlSafe(ddl.replace("\r\n", "\n")).into_sql_str(),
        false,
    )
}

fn audit_dlq_recovery_migration(ddl: &str) -> Migration {
    Migration::new(
        12,
        "audit dlq recovery".into(),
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

// SQLx PostgreSQL 0.9.1: src/migrate.rs, ensure_migrations_table.
// Share the same ledger catalog check before and after migration and in readiness.
macro_rules! ledger_catalog {
    () => {
        r#"
ledger AS MATERIALIZED (
    SELECT oid, relowner, relacl, relkind, relpersistence, relrowsecurity, relforcerowsecurity, relispartition
    FROM pg_catalog.pg_class WHERE oid = to_regclass('public._sqlx_migrations')
), ledger_attributes AS (
    SELECT a.*, pg_get_expr(d.adbin, d.adrelid, false) AS default_expr
    FROM ledger l JOIN pg_catalog.pg_attribute a ON a.attrelid = l.oid
    LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
    WHERE a.attnum > 0 AND NOT a.attisdropped
), valid_ledger AS (
    SELECT l.oid FROM ledger l
    WHERE l.relkind = 'r' AND l.relpersistence = 'p'
      AND NOT l.relrowsecurity AND NOT l.relforcerowsecurity AND NOT l.relispartition
      AND NOT EXISTS (SELECT FROM pg_catalog.pg_rewrite rw WHERE rw.ev_class = l.oid)
      AND NOT EXISTS (SELECT FROM pg_catalog.pg_inherits inh WHERE inh.inhrelid = l.oid)
      AND NOT EXISTS (SELECT FROM pg_catalog.pg_inherits inh WHERE inh.inhparent = l.oid)
      AND NOT EXISTS (SELECT FROM pg_catalog.pg_trigger t WHERE t.tgrelid = l.oid)
      AND (SELECT count(*) FROM ledger_attributes) = 6
      AND (
          SELECT count(*)
          FROM ledger_attributes a JOIN (VALUES
              (1, 'version',        'pg_catalog.int8'::regtype,        0::oid, NULL::text),
              (2, 'description',    'pg_catalog.text'::regtype,        'pg_catalog."default"'::regcollation::oid, NULL),
              (3, 'installed_on',   'pg_catalog.timestamptz'::regtype, 0::oid, 'now()'),
              (4, 'success',        'pg_catalog.bool'::regtype,        0::oid, NULL),
              (5, 'checksum',       'pg_catalog.bytea'::regtype,       0::oid, NULL),
              (6, 'execution_time', 'pg_catalog.int8'::regtype,        0::oid, NULL)
          ) AS expected(attnum, attname, type_oid, collation_oid, default_expr)
          ON a.attnum = expected.attnum AND a.attname = expected.attname
              AND a.atttypid = expected.type_oid AND a.attcollation = expected.collation_oid
              AND a.default_expr IS NOT DISTINCT FROM expected.default_expr
          WHERE a.attnotnull AND a.atttypmod = -1 AND a.attndims = 0
            AND a.attidentity = '' AND a.attgenerated = ''
      ) = 6
      AND NOT EXISTS (
          SELECT FROM pg_catalog.pg_constraint c WHERE c.conrelid = l.oid
            AND (c.contype NOT IN ('n', 'p') OR NOT c.convalidated OR NOT c.conenforced)
      )
      AND (SELECT count(*) FROM pg_catalog.pg_index i WHERE i.indrelid = l.oid) = 1
      AND EXISTS (
          SELECT FROM pg_catalog.pg_constraint c
          JOIN pg_catalog.pg_index i ON i.indexrelid = c.conindid AND i.indrelid = l.oid
          WHERE c.conrelid = l.oid AND c.contype = 'p' AND c.conkey = ARRAY[1::smallint]
            AND NOT c.condeferrable AND NOT c.condeferred
            AND i.indisprimary AND i.indisunique AND i.indimmediate
            AND i.indisvalid AND i.indisready AND i.indislive
            AND i.indnatts = 1 AND i.indnkeyatts = 1 AND i.indkey[0] = 1
            AND i.indpred IS NULL AND i.indexprs IS NULL
      )
)
"#
    };
}

const MIGRATION_PREFLIGHT: &str = concat!(
    "WITH ",
    ledger_catalog!(),
    "
SELECT current_setting('server_version_num') = $1
    AND current_setting('session_replication_role') IN ('origin', 'local')
    AND current_setting('transaction_read_only') = 'off'
    AND (NOT EXISTS (SELECT FROM ledger) OR EXISTS (SELECT FROM valid_ledger))
"
);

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
        let compatible: bool = sqlx::query_scalar(MIGRATION_PREFLIGHT)
            .bind(POSTGRES_VERSION)
            .fetch_one(&mut connection)
            .await
            .map_err(|_| MigrationError::Unavailable)?;
        if !compatible {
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
        if !schema_is_current(&mut connection, false)
            .await
            .unwrap_or(false)
        {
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

// Deparse names, types and expressions under a fixed search path, then sort by bytes.
// Catalog OIDs are join keys only. The projection carries no owners, ACLs or tenant rows.
const SCHEMA_QUERY: &str = concat!(
    "WITH RECURSIVE ",
    ledger_catalog!(),
    r#", reachable_roles(oid, can_assume) AS (
    SELECT oid, true FROM pg_catalog.pg_roles WHERE $5 AND rolname IN (session_user, current_user)
    UNION
    -- INHERIT carries ADMIN authority, but does not let the runtime SET that identity.
    -- An available ADMIN option can grant SET. The closure has two states per role.
    SELECT membership.roleid, next.can_assume FROM reachable_roles r
    JOIN pg_catalog.pg_auth_members membership ON membership.member = r.oid
    CROSS JOIN (VALUES (true), (false)) AS next(can_assume)
    WHERE (next.can_assume AND (membership.admin_option OR (r.can_assume AND membership.set_option)))
       OR (NOT next.can_assume AND membership.inherit_option)
), protected_schemas AS MATERIALIZED (
    SELECT oid, nspname, nspowner, nspacl
    FROM pg_catalog.pg_namespace WHERE nspname IN ('aw', 'public')
), aw_schema AS (
    SELECT oid FROM protected_schemas WHERE nspname = 'aw'
), hub_database AS (
    SELECT datdba, datacl FROM pg_catalog.pg_database WHERE datname = current_database()
), relations AS MATERIALIZED (
    SELECT c.* FROM pg_catalog.pg_class c JOIN aw_schema s ON s.oid = c.relnamespace
), domains AS MATERIALIZED (
    SELECT t.* FROM pg_catalog.pg_type t JOIN aw_schema s ON s.oid = t.typnamespace
    WHERE t.typtype = 'd'
), object_owners(owner) AS (
    SELECT datdba FROM hub_database
    UNION SELECT nspowner FROM protected_schemas
    UNION SELECT relowner FROM relations
    UNION SELECT typowner FROM domains
    UNION SELECT relowner FROM ledger
), protected_tables AS (
    SELECT oid, relacl FROM relations WHERE relkind IN ('r', 'p')
    UNION ALL SELECT oid, relacl FROM ledger
), grant_options(grantee) AS MATERIALIZED (
    -- Ordinary grants allow runtime operations. Grant options delegate access to other roles.
    SELECT DISTINCT permission.grantee
    FROM (
        SELECT datacl AS acl FROM hub_database
        UNION ALL SELECT nspacl FROM protected_schemas
        UNION ALL SELECT relacl FROM protected_tables
        UNION ALL SELECT typacl FROM domains
        UNION ALL
        SELECT a.attacl FROM protected_tables r JOIN pg_catalog.pg_attribute a ON a.attrelid = r.oid
        WHERE a.attnum > 0 AND NOT a.attisdropped AND a.attacl IS NOT NULL
    ) protected_objects
    CROSS JOIN LATERAL pg_catalog.aclexplode(protected_objects.acl) permission
    WHERE permission.is_grantable AND permission.grantee <> 0
), catalog_rows(entry) AS (
    SELECT jsonb_build_array('relation', r.relname, r.relkind, r.relpersistence,
                             r.relrowsecurity, r.relforcerowsecurity, r.relispartition,
                             am.amname)::text
    FROM relations r LEFT JOIN pg_catalog.pg_am am ON am.oid = r.relam
    UNION ALL
    SELECT jsonb_build_array('column', r.relname, a.attnum, a.attname,
                             format_type(a.atttypid, a.atttypmod), a.attnotnull,
                             a.attidentity, a.attgenerated, n.nspname, lc.collname,
                             pg_get_expr(d.adbin, d.adrelid, false))::text
    FROM relations r JOIN pg_catalog.pg_attribute a ON a.attrelid = r.oid
    LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = r.oid AND d.adnum = a.attnum
    LEFT JOIN pg_catalog.pg_collation lc ON lc.oid = a.attcollation
    LEFT JOIN pg_catalog.pg_namespace n ON n.oid = lc.collnamespace
    WHERE r.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped
    UNION ALL
    SELECT jsonb_build_array('domain', t.typname, format_type(t.typbasetype, t.typtypmod),
                             t.typnotnull, n.nspname, lc.collname,
                             pg_get_expr(t.typdefaultbin, 0, false))::text
    FROM domains t
    LEFT JOIN pg_catalog.pg_collation lc ON lc.oid = t.typcollation
    LEFT JOIN pg_catalog.pg_namespace n ON n.oid = lc.collnamespace
    UNION ALL
    SELECT jsonb_build_array('constraint', r.relname, t.typname, c.conname, c.contype,
                             c.conenforced, c.convalidated, c.condeferrable, c.condeferred,
                             pg_get_constraintdef(c.oid, false))::text
    FROM pg_catalog.pg_constraint c JOIN aw_schema s ON s.oid = c.connamespace
    LEFT JOIN relations r ON r.oid = c.conrelid
    LEFT JOIN domains t ON t.oid = c.contypid
    UNION ALL
    SELECT jsonb_build_array('index', r.relname, i.indisvalid, i.indisready, i.indislive,
                             pg_get_indexdef(r.oid, 0, false))::text
    FROM relations r JOIN pg_catalog.pg_index i ON i.indexrelid = r.oid
    UNION ALL
    -- Internal FK trigger names embed OIDs. The constraint, event and function identify them.
    SELECT jsonb_build_array('trigger', r.relname, cn.nspname, cr.relname, c.conname,
                             CASE WHEN NOT t.tgisinternal THEN t.tgname END,
                             pn.nspname, p.proname, t.tgtype, t.tgenabled, t.tgisinternal,
                             t.tgdeferrable, t.tginitdeferred)::text
    FROM relations r JOIN pg_catalog.pg_trigger t ON t.tgrelid = r.oid
    JOIN pg_catalog.pg_proc p ON p.oid = t.tgfoid
    JOIN pg_catalog.pg_namespace pn ON pn.oid = p.pronamespace
    LEFT JOIN pg_catalog.pg_constraint c ON c.oid = t.tgconstraint
    LEFT JOIN pg_catalog.pg_class cr ON cr.oid = c.conrelid
    LEFT JOIN pg_catalog.pg_namespace cn ON cn.oid = c.connamespace
), bounded AS MATERIALIZED (
    SELECT CASE WHEN octet_length(entry) <= 4096 THEN entry END AS entry
    FROM catalog_rows LIMIT 4097
), fingerprint AS (
    SELECT CASE WHEN count(*) BETWEEN 1 AND 4096 AND count(entry) = count(*)
           THEN encode(sha256(convert_to(string_agg(entry, E'\n' ORDER BY entry COLLATE "C"),
                                         'UTF8')), 'hex') END AS digest
    FROM bounded
)
SELECT current_setting('server_version_num') = $1
    AND current_setting('session_replication_role') IN ('origin', 'local')
    AND current_setting('transaction_read_only') = 'off'
    AND has_schema_privilege('aw', 'USAGE')
    AND CASE WHEN EXISTS (SELECT FROM valid_ledger) THEN (
        SELECT count(*) = 7
            AND count(*) FILTER (WHERE version = $2 AND success AND checksum = $3) = 1
            AND count(*) FILTER (WHERE version = $6 AND success AND checksum = $7) = 1
            AND count(*) FILTER (WHERE version = $8 AND success AND checksum = $9) = 1
            AND count(*) FILTER (WHERE version = $10 AND success AND checksum = $11) = 1
            AND count(*) FILTER (WHERE version = $12 AND success AND checksum = $13) = 1
            AND count(*) FILTER (WHERE version = $14 AND success AND checksum = $15) = 1
            AND count(*) FILTER (WHERE version = $16 AND success AND checksum = $17) = 1
        FROM public._sqlx_migrations
    ) ELSE false END
    AND (SELECT digest IS NOT DISTINCT FROM $4 FROM fingerprint)
    -- The canonical tables have no rewrite rules or inheritance edges, even across schemas.
    AND NOT EXISTS (
        SELECT FROM relations rel
        WHERE rel.relkind IN ('r', 'p')
          AND (EXISTS (SELECT FROM pg_catalog.pg_rewrite rw WHERE rw.ev_class = rel.oid)
           OR EXISTS (SELECT FROM pg_catalog.pg_inherits inh WHERE inh.inhrelid = rel.oid)
           OR EXISTS (SELECT FROM pg_catalog.pg_inherits inh WHERE inh.inhparent = rel.oid))
    )
    AND NOT EXISTS (
        SELECT FROM reachable_roles eligible JOIN pg_catalog.pg_roles r ON r.oid = eligible.oid
        WHERE eligible.can_assume
          AND (r.rolsuper OR r.rolcreaterole OR r.rolcreatedb OR r.rolbypassrls OR r.rolreplication
               OR EXISTS (
                   -- PostgreSQL reserves pg_ for built-in roles.
                   SELECT FROM pg_catalog.pg_roles predefined
                   WHERE starts_with(predefined.rolname::text, 'pg_')
                     AND pg_has_role(r.oid, predefined.oid, 'USAGE')
               ))
               OR has_database_privilege(r.oid, current_database(), 'CREATE')
               OR has_parameter_privilege(r.oid, 'session_replication_role', 'SET')
               OR has_schema_privilege(r.oid, 'aw', 'CREATE')
               OR has_schema_privilege(r.oid, 'public', 'CREATE')
               OR has_table_privilege(
                   r.oid, 'public._sqlx_migrations', 'INSERT, UPDATE, DELETE, TRUNCATE, TRIGGER'
               )
               OR has_any_column_privilege(r.oid, 'public._sqlx_migrations', 'INSERT, UPDATE')
               OR EXISTS (SELECT FROM object_owners o WHERE pg_has_role(r.oid, o.owner, 'USAGE'))
               OR EXISTS (SELECT FROM grant_options g WHERE pg_has_role(r.oid, g.grantee, 'USAGE'))
               OR EXISTS (
                   SELECT FROM relations rel WHERE rel.relkind IN ('r', 'p')
                     AND has_table_privilege(r.oid, rel.oid, 'TRIGGER')
               )
    )
"#
);

async fn schema_is_current<'c>(
    connection: impl Executor<'c, Database = sqlx::Postgres>,
    runtime_role_required: bool,
) -> Result<bool, sqlx::Error> {
    let mut embedded = migrator().iter();
    let foundation = embedded.next().expect("embedded foundation migration");
    let usage = embedded.next().expect("embedded usage migration");
    let git_reviews = embedded.next().expect("embedded git reviews migration");
    let folders_created_at = embedded
        .next()
        .expect("embedded folders created_at migration");
    let project_links = embedded.next().expect("embedded project links migration");
    let service_authority = embedded
        .next()
        .expect("embedded service authority migration");
    let audit_dlq_recovery = embedded
        .next()
        .expect("embedded audit dlq recovery migration");
    sqlx::query_scalar(SCHEMA_QUERY)
        .bind(POSTGRES_VERSION)
        .bind(foundation.version)
        .bind(foundation.checksum.as_ref())
        .bind(FOUNDATION_CATALOG_SHA256)
        .bind(runtime_role_required)
        .bind(usage.version)
        .bind(usage.checksum.as_ref())
        .bind(git_reviews.version)
        .bind(git_reviews.checksum.as_ref())
        .bind(folders_created_at.version)
        .bind(folders_created_at.checksum.as_ref())
        .bind(project_links.version)
        .bind(project_links.checksum.as_ref())
        .bind(service_authority.version)
        .bind(service_authority.checksum.as_ref())
        .bind(audit_dlq_recovery.version)
        .bind(audit_dlq_recovery.checksum.as_ref())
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
        let versions: Vec<i64> = migrator()
            .iter()
            .map(|migration| migration.version)
            .collect();
        assert_eq!(versions, vec![1, 7, 8, 9, 10, 11, 12]);
        for (label, sql) in [
            (
                "usage",
                include_str!("../migrations/0007_usage.sql").replace("\r\n", "\n"),
            ),
            (
                "git reviews",
                include_str!("../migrations/0008_git_reviews.sql").replace("\r\n", "\n"),
            ),
        ] {
            let upper = sql.to_ascii_uppercase();
            for verb in [
                "CREATE", "ALTER", "DROP", "GRANT", "REVOKE", "INSERT", "UPDATE", "DELETE",
            ] {
                assert!(
                    !upper.contains(verb),
                    "{verb} must stay out of the comment-only {label} migration"
                );
            }
        }
        let usage = include_str!("../migrations/0007_usage.sql").replace("\r\n", "\n");
        assert_eq!(
            usage_migration(&usage).checksum,
            usage_migration(&usage.replace('\n', "\r\n")).checksum
        );
        let git_reviews = include_str!("../migrations/0008_git_reviews.sql").replace("\r\n", "\n");
        assert_eq!(
            git_reviews_migration(&git_reviews).checksum,
            git_reviews_migration(&git_reviews.replace('\n', "\r\n")).checksum
        );
        let folders_created_at =
            include_str!("../migrations/0009_folders_created_at.sql").replace("\r\n", "\n");
        assert_eq!(
            folders_created_at_migration(&folders_created_at).checksum,
            folders_created_at_migration(&folders_created_at.replace('\n', "\r\n")).checksum
        );
        let folders_upper = folders_created_at.to_ascii_uppercase();
        assert!(folders_upper.contains("ALTER TABLE AW.FOLDERS"));
        assert!(folders_upper.contains("ADD COLUMN CREATED_AT TIMESTAMPTZ NOT NULL DEFAULT NOW()"));
        for verb in ["DROP", "TRUNCATE", "DELETE"] {
            assert!(
                !folders_upper.contains(verb),
                "{verb} must stay out of the additive folders created_at migration"
            );
        }
        let project_links = PROJECT_LINKS_DDL.replace("\r\n", "\n");
        assert_eq!(
            project_links_migration(&project_links).checksum,
            project_links_migration(&project_links.replace('\n', "\r\n")).checksum
        );
        let statements: Vec<&str> = project_links
            .lines()
            .filter(|line| !line.starts_with("--"))
            .flat_map(str::split_whitespace)
            .collect();
        assert_eq!(
            statements.join(" "),
            "ALTER TABLE aw.projects ADD COLUMN description text; \
             ALTER TABLE aw.project_repositories \
             ADD COLUMN revision aw.positive_revision NOT NULL DEFAULT 1, \
             ADD COLUMN archived_at timestamptz;"
        );
        let service_authority = SERVICE_AUTHORITY_DDL.replace("\r\n", "\n");
        assert_eq!(
            service_authority_migration(&service_authority).checksum,
            service_authority_migration(&service_authority.replace('\n', "\r\n")).checksum
        );
        let statements: Vec<&str> = service_authority
            .lines()
            .filter(|line| !line.starts_with("--"))
            .flat_map(str::split_whitespace)
            .collect();
        assert_eq!(
            statements.join(" "),
            "ALTER TABLE aw.agents ADD COLUMN permission_ceiling aw.object_json; \
             ALTER TABLE aw.agent_sessions ADD COLUMN reported_work_state text \
             CHECK (reported_work_state IN \
             ('idle', 'working', 'blocked', 'waiting', 'reviewing', 'unknown')); \
             ALTER TABLE aw.integrations ADD COLUMN reporter_principal_id uuid, \
             ADD FOREIGN KEY (workspace_id, reporter_principal_id) \
             REFERENCES aw.principals (workspace_id, principal_id); \
             CREATE TABLE aw.service_principals ( \
             workspace_id uuid NOT NULL, \
             principal_id uuid NOT NULL, \
             name text NOT NULL, \
             permission_ceiling aw.object_json NOT NULL, \
             revision aw.positive_revision NOT NULL DEFAULT 1, \
             created_at timestamptz NOT NULL, \
             PRIMARY KEY (workspace_id, principal_id), \
             FOREIGN KEY (workspace_id, principal_id) \
             REFERENCES aw.principals (workspace_id, principal_id) );"
        );
        let audit_dlq_recovery = AUDIT_DLQ_RECOVERY_DDL.replace("\r\n", "\n");
        assert_eq!(
            audit_dlq_recovery_migration(&audit_dlq_recovery).checksum,
            audit_dlq_recovery_migration(&audit_dlq_recovery.replace('\n', "\r\n")).checksum
        );
        let audit_dlq_upper = audit_dlq_recovery.to_ascii_uppercase();
        for verb in ["DROP", "TRUNCATE", "DELETE", "UPDATE"] {
            assert!(
                !audit_dlq_upper.contains(verb),
                "{verb} must stay out of the additive audit/DLQ/recovery migration"
            );
        }
        let statements: Vec<&str> = audit_dlq_recovery
            .lines()
            .filter(|line| !line.starts_with("--"))
            .flat_map(str::split_whitespace)
            .collect();
        assert_eq!(
            statements.join(" "),
            "ALTER TABLE aw.projects \
             ADD COLUMN allow_partial_recovery_restart boolean NOT NULL DEFAULT false; \
             ALTER TABLE aw.audit_records \
             ADD COLUMN request_id uuid; \
             CREATE TABLE aw.dead_letters ( \
             workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id), \
             dead_letter_id uuid NOT NULL, \
             revision aw.positive_revision NOT NULL DEFAULT 1, \
             event_id uuid NOT NULL, \
             project_id uuid, \
             recipient_principal_id uuid, \
             target_type text, \
             target_id uuid, \
             target_project_id uuid, \
             inbox_item_id uuid, \
             external_operation_id uuid, \
             source_job_id uuid, \
             redrive_job_id uuid, \
             execution_fence_id uuid, \
             attempts integer NOT NULL CHECK (attempts >= 1), \
             redrive_count integer NOT NULL DEFAULT 0 CHECK (redrive_count >= 0), \
             safe_reason text NOT NULL CHECK (length(btrim(safe_reason)) > 0 AND length(safe_reason) <= 1000), \
             status text NOT NULL DEFAULT 'dead' CHECK (status IN ('dead', 'redrive_queued', 'resolved')), \
             recorded_at timestamptz NOT NULL, \
             redrive_requested_at timestamptz, \
             redrive_requested_by_principal_id uuid, \
             redrive_reason text, \
             resolved_at timestamptz, \
             PRIMARY KEY (workspace_id, dead_letter_id), \
             FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id), \
             FOREIGN KEY (workspace_id, recipient_principal_id) REFERENCES aw.principals (workspace_id, principal_id), \
             FOREIGN KEY (workspace_id, target_project_id) REFERENCES aw.projects (workspace_id, project_id), \
             FOREIGN KEY (workspace_id, inbox_item_id) REFERENCES aw.inbox_items (workspace_id, inbox_item_id), \
             FOREIGN KEY (workspace_id, external_operation_id) REFERENCES aw.external_operations (workspace_id, external_operation_id), \
             FOREIGN KEY (workspace_id, source_job_id) REFERENCES aw.jobs (workspace_id, job_id), \
             FOREIGN KEY (workspace_id, redrive_job_id) REFERENCES aw.jobs (workspace_id, job_id), \
             FOREIGN KEY (workspace_id, redrive_requested_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id), \
             CHECK ((target_type IS NULL) = (target_id IS NULL)), \
             CHECK (target_type IS NULL OR length(btrim(target_type)) > 0), \
             CHECK (target_project_id IS NULL OR target_id IS NOT NULL), \
             CHECK ((status = 'redrive_queued') = (execution_fence_id IS NOT NULL)), \
             CHECK ((status = 'resolved') = (resolved_at IS NOT NULL)), \
             CHECK (num_nonnulls(redrive_requested_at, redrive_requested_by_principal_id, redrive_reason) IN (0, 3)), \
             CHECK (redrive_reason IS NULL OR (length(btrim(redrive_reason)) > 0 AND length(redrive_reason) <= 1000)), \
             CHECK (redrive_requested_at >= recorded_at), \
             CHECK (resolved_at >= recorded_at) ); \
             CREATE INDEX dead_letters_recorded_idx \
             ON aw.dead_letters (workspace_id, recorded_at DESC, dead_letter_id); \
             CREATE INDEX dead_letters_status_idx \
             ON aw.dead_letters (workspace_id, status, recorded_at DESC, dead_letter_id); \
             CREATE INDEX dead_letters_event_idx \
             ON aw.dead_letters (workspace_id, event_id); \
             CREATE INDEX dead_letters_project_idx \
             ON aw.dead_letters (workspace_id, project_id, recorded_at DESC, dead_letter_id) \
             WHERE project_id IS NOT NULL;"
        );
    }
}

#[derive(Clone)]
pub struct PostgresReadiness(PgPool);

impl PostgresReadiness {
    pub fn pool(&self) -> PgPool {
        self.0.clone()
    }

    pub fn new(options: DatabaseOptions) -> Self {
        let options = options
            .0
            .application_name("aw-hub-runtime")
            .options([("statement_timeout", "1500ms"), ("lock_timeout", "1000ms")]);
        Self(
            PgPoolOptions::new()
                .max_connections(8)
                .acquire_timeout(READINESS_TIMEOUT)
                .connect_lazy_with(options),
        )
    }
}

impl RuntimeReadiness for PostgresReadiness {
    async fn check(&self) -> Result<(), Unavailable> {
        timeout(READINESS_TIMEOUT, async {
            let mut connection = self.0.acquire().await.map_err(|_| Unavailable)?;
            if !schema_is_current(&mut *connection, true)
                .await
                .map_err(|_| Unavailable)?
            {
                return Err(Unavailable);
            }
            Ok(())
        })
        .await
        .map_err(|_| Unavailable)?
    }
}
