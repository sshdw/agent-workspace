//! TASK-10, single-machine diagnostic only. Use tests/integration/run.py locally.
//! Never drop, reuse or reset another test's database.
use std::{
    env,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::Url;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

fn secret() -> String {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fixture_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "postgres"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some_and(|port| port != 0)
        && url.username() == "aw_foundation_admin"
        && url.password().is_some_and(|s| !s.is_empty())
        && url.path() == "/aw_foundation_test"
        && url.query() == Some("sslmode=disable")
        && url.fragment().is_none())
    .then_some(url)
}

#[test]
fn requires_explicit_loopback_fixture() {
    let good =
        "postgres://aw_foundation_admin:dummy@127.0.0.1:5432/aw_foundation_test?sslmode=disable";
    assert!(fixture_url(good).is_some());
    for other in [
        good.replace("127.0.0.1", "example.test"),
        good.replace("aw_foundation_test", "other"),
        format!("{good}&host=example.test"),
        good.replace(":5432", ""),
    ] {
        assert!(fixture_url(&other).is_none());
    }
}

// Children never inherit the fixture admin DSN, provider environment or other Hub settings.
fn child(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear().stdin(Stdio::null()).stderr(Stdio::null());
    for name in [
        "PATH",
        "SystemRoot",
        "LD_LIBRARY_PATH",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}

async fn fresh_database() -> (PgPool, Url) {
    let mut url = fixture_url(&env::var("AW_FOUNDATION_ADMIN_DATABASE_URL").unwrap())
        .expect("only the disposable loopback PostgreSQL fixture is supported");
    let admin = PgPool::connect(url.as_str())
        .await
        .expect("fixture connection");
    let suffix = Uuid::new_v4().simple();
    let name = format!("t10_{suffix}");
    let migration = format!("t10_migration_{suffix}");
    let runtime = format!("t10_runtime_{suffix}");
    let migration_key = secret();
    let runtime_key = secret();

    // Every interpolation is a local UUID, hex random value, or fixed prefix.
    // Cluster teardown belongs to the launcher.
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .expect("isolated database");
    admin.close().await;
    url.set_path(&name);
    let db = PgPool::connect(url.as_str())
        .await
        .expect("test database connection");
    let setup = format!(
        "CREATE ROLE {migration} LOGIN PASSWORD '{migration_key}';
         CREATE ROLE {runtime} LOGIN PASSWORD '{runtime_key}';
         GRANT CREATE ON DATABASE {name} TO {migration};
         GRANT CREATE ON SCHEMA public TO {migration};"
    );
    assert!(
        sqlx::raw_sql(AssertSqlSafe(setup))
            .execute(&db)
            .await
            .is_ok(),
        "provision fixture roles"
    );
    url.set_username(&migration).unwrap();
    url.set_password(Some(&migration_key)).unwrap();
    let status = child(env!("CARGO_BIN_EXE_aw-hub"))
        .arg("migrate")
        .env("AW_HUB_MIGRATION_DATABASE_URL", url.as_str())
        .status()
        .expect("migrate");
    assert!(status.success(), "fixture migration failed");
    let grants = format!(
        "GRANT USAGE ON SCHEMA aw TO {runtime};
         GRANT SELECT ON public._sqlx_migrations TO {runtime};
         GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter
            TO {runtime};
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO {runtime};"
    );
    sqlx::raw_sql(AssertSqlSafe(grants))
        .execute(&db)
        .await
        .expect("runtime grants");
    url.set_username(&runtime).unwrap();
    url.set_password(Some(&runtime_key)).unwrap();
    (db, url)
}

struct Hub(Child);
impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL 18.7 cluster and a freshly built aw CLI"]
async fn shared_workflow() {
    let (db, runtime) = fresh_database().await;
    let setup = secret();
    let mut digest = Sha256::new();
    digest.update(b"aw/bootstrap/v1\0");
    digest.update(setup.as_bytes());
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", reserved.local_addr().unwrap());
    let mut hub = Hub(child(env!("CARGO_BIN_EXE_aw-hub"))
        .arg("serve")
        .env("AW_HUB_DATABASE_URL", runtime.as_str())
        .env("AW_HUB_LISTEN_ADDR", "127.0.0.1:0")
        .env(
            "AW_HUB_BOOTSTRAP_SECRET_DIGEST",
            digest
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        )
        .env("AW_HUB_TRUSTED_ORIGIN", &origin)
        .env("AW_HUB_CSRF_HMAC_KEY", secret())
        .env("AW_HUB_DEPLOYMENT_INCARNATION", Uuid::new_v4().to_string())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start Hub"));
    let stdout = hub.0.stdout.take().unwrap();
    let first = tokio::task::spawn_blocking(move || BufReader::new(stdout).lines().next());
    let line = tokio::time::timeout(Duration::from_secs(15), first)
        .await
        .expect("Hub startup deadline")
        .unwrap()
        .expect("Hub startup")
        .unwrap();
    let port: u16 = line
        .strip_prefix("aw-hub: listening on port ")
        .unwrap()
        .parse()
        .unwrap();
    let aw = Path::new(env!("CARGO_BIN_EXE_aw-hub"))
        .with_file_name(format!("aw{}", env::consts::EXE_SUFFIX));
    assert!(aw.is_file(), "run cargo build --locked -p aw first");
    let flow = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/integration/flow.py");
    let input = json!({
        "port": port, "origin": origin, "aw": aw, "setup": setup,
        "spa": env::var("AW_TASK10_SPA").as_deref() == Ok("1"),
        "chromium": env::var("AW_TASK10_CHROMIUM").ok()
    });
    drop(reserved);
    let mut client = child(if cfg!(windows) { "python" } else { "python3" })
        .args(["-B", "-I"])
        .arg(flow)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start integration client");
    client
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    assert!(
        client.wait().unwrap().success(),
        "TASK-10 diagnostic failed"
    );

    // Independent storage evidence for the cross-surface retries.
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM aw.task_attempts),
                (SELECT count(*) FROM aw.task_results),
                (SELECT count(*) FROM aw.outbox_events WHERE event_type = 'result.published')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1));
}
