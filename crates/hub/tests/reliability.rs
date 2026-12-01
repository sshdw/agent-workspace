use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Once,
    time::Duration,
};

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::time::timeout;
use uuid::Uuid;

const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const ORIGIN: &str = "https://hub.example.test";
const BOOTSTRAP_SECRET: &str = "bootstrap-secret-fixture-value-ok";
const PASSWORD: &str = "fixture passphrase exact";
const CSRF_KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

fn credential_expiry() -> String {
    const DAY: u64 = 86_400;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_secs();
    let target = now + 7 * DAY;
    let days = target / DAY;
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let sod = target % DAY;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000000Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn bootstrap_digest() -> String {
    let mut sha = Sha256::new();
    sha.update(b"aw/bootstrap/v1\0");
    sha.update(BOOTSTRAP_SECRET.as_bytes());
    sha.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aw-hub"));
    for (key, _) in env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("AW_HUB_") || name.starts_with("PG") {
            command.env_remove(key);
        }
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

struct RunningChild(Option<Child>);

impl Drop for RunningChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Hub {
    _child: RunningChild,
    base: String,
    client: Client,
}

impl Hub {
    async fn launch(database: &str) -> Self {
        let mut child = RunningChild(Some(
            command(&["serve"])
                .env(RUNTIME_DSN, database)
                .env(LISTEN_ADDR, "127.0.0.1:0")
                .env("AW_HUB_BOOTSTRAP_SECRET_DIGEST", bootstrap_digest())
                .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
                .env("AW_HUB_CSRF_HMAC_KEY", CSRF_KEY)
                .env("AW_HUB_DEPLOYMENT_INCARNATION", INCARNATION)
                .spawn()
                .expect("start the product Hub binary"),
        ));
        let stdout = child.0.as_mut().unwrap().stdout.take().unwrap();
        let announcement = tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            line
        });
        let line = timeout(Duration::from_secs(10), announcement)
            .await
            .unwrap()
            .unwrap();
        let port: u16 = line
            .trim()
            .strip_prefix("aw-hub: listening on port ")
            .unwrap()
            .parse()
            .unwrap();
        static TLS: Once = Once::new();
        TLS.call_once(|| {
            rustls::crypto::ring::default_provider()
                .install_default()
                .unwrap()
        });
        Self {
            _child: child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap(),
        }
    }
}

async fn json_at(response: reqwest::Response, status: StatusCode) -> Value {
    let actual = response.status();
    let replay = response
        .headers()
        .get("idempotent-replay")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(actual, status, "{body}");
    let mut value: Value = serde_json::from_str(&body).unwrap();
    value["_replay"] = json!(replay);
    value["_content_type"] = json!(content_type);
    value
}

async fn admin_sql(pool: &PgPool, sql: &'static str) {
    sqlx::raw_sql(sql).execute(pool).await.unwrap();
}

async fn admin_stmt(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

fn migrate(url: &str) {
    let output = command(&["migrate"])
        .env(MIGRATION_DSN, url)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn renew_checkpoint_loss_and_cursor_replay() {
    let fixture = env::var(ADMIN_DSN).expect("provide the dedicated disposable test database URL");
    let url = reqwest::Url::parse(&fixture).unwrap();
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(url.path(), "/aw_foundation_test");
    assert_eq!(url.username(), "aw_foundation_admin");
    assert!(url.password() == Some("foundation-admin-fixture"));
    assert_eq!(url.query(), Some("sslmode=disable"));
    let mut maintenance_url = url.clone();
    maintenance_url.set_path("/postgres");
    let maintenance = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect(maintenance_url.as_str())
        .await
        .unwrap();
    admin_stmt(
        &maintenance,
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
            WHERE datname = 'aw_foundation_test' AND pid <> pg_backend_pid()",
    )
    .await;
    admin_stmt(
        &maintenance,
        "DROP DATABASE IF EXISTS aw_foundation_test WITH (FORCE)",
    )
    .await;
    admin_stmt(&maintenance, "CREATE DATABASE aw_foundation_test").await;
    maintenance.close().await;
    let admin = PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .connect(fixture.as_str())
        .await
        .unwrap();
    admin_sql(
        &admin,
        "
        DO $$ BEGIN
            CREATE ROLE aw_foundation_migration LOGIN PASSWORD 'foundation-migration-fixture';
        EXCEPTION WHEN duplicate_object THEN NULL; END $$;
        DO $$ BEGIN
            CREATE ROLE aw_foundation_runtime LOGIN PASSWORD 'foundation-runtime-fixture';
        EXCEPTION WHEN duplicate_object THEN NULL; END $$;
        GRANT CREATE ON DATABASE aw_foundation_test TO aw_foundation_migration;
        GRANT CREATE ON SCHEMA public TO aw_foundation_migration;
        ",
    )
    .await;
    let mut migration_url = url.clone();
    migration_url
        .set_username("aw_foundation_migration")
        .unwrap();
    migration_url
        .set_password(Some("foundation-migration-fixture"))
        .unwrap();
    let mut runtime_url = url.clone();
    runtime_url.set_username("aw_foundation_runtime").unwrap();
    runtime_url
        .set_password(Some("foundation-runtime-fixture"))
        .unwrap();
    migrate(migration_url.as_str());
    admin_sql(
        &admin,
        "
        GRANT USAGE ON SCHEMA aw TO aw_foundation_runtime;
        GRANT SELECT ON public._sqlx_migrations TO aw_foundation_runtime;
        GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter
            TO aw_foundation_runtime;
        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO aw_foundation_runtime;
        ",
    )
    .await;

    let hub = Hub::launch(runtime_url.as_str()).await;
    let expires = credential_expiry();
    let created = hub
        .client
        .post(format!("{}/v1/auth/bootstrap", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "setup_secret": BOOTSTRAP_SECRET,
            "email": "owner@example.test",
            "password": PASSWORD,
            "display_name": "Owner",
            "workspace_name": "Primary"
        }))
        .send()
        .await
        .unwrap();
    let cookie = created.headers()["set-cookie"].to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let bootstrap = json_at(created, StatusCode::CREATED).await;
    let workspace = bootstrap["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let csrf = bootstrap["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let project = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/projects", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "name": "Reliability", "review_policy": {} }))
        .send()
        .await
        .unwrap();
    let project_id = json_at(project, StatusCode::CREATED).await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    async fn make_task(
        hub: &Hub,
        cookie: &str,
        csrf: &str,
        workspace: &str,
        project: &str,
        title: &str,
    ) -> String {
        let response = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({
                "project_id": project,
                "title": title,
                "description": "Reliability fixture.",
                "priority": 0,
                "acceptance_criteria": ["lease stays fenced"]
            }))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::CREATED).await["task_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let task_id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Renew").await;
    let loss_id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Expire").await;
    let release_id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Release").await;

    async fn claim(hub: &Hub, cookie: &str, csrf: &str, workspace: &str, task_id: &str) -> Value {
        let response = hub
            .client
            .post(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}/claim",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "expected_revision": "1" }))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::OK).await
    }
    let claimed = claim(&hub, &cookie, &csrf, &workspace, &task_id).await;
    let lease_id = claimed["lease"]["lease_id"].as_str().unwrap().to_owned();
    let attempt_id = claimed["lease"]["attempt_id"].as_str().unwrap().to_owned();
    let original_expiry = claimed["lease"]["expires_at"].as_str().unwrap().to_owned();
    assert_eq!(claimed["lease"]["generation"], "1");

    let snapshot = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/events/snapshot?projection=task&task_id={task_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let snapshot = json_at(snapshot, StatusCode::OK).await;
    let cursor = snapshot["resume_cursor"].as_str().unwrap().to_owned();
    assert!(snapshot["next_cursor"].is_null());
    assert!(cursor.len() >= 16);

    tokio::time::sleep(Duration::from_secs(1)).await;
    let renew_key = Uuid::new_v4().to_string();
    let renew_body = json!({
        "ownership": {
            "attempt_id": attempt_id,
            "lease_id": lease_id,
            "generation": "1"
        },
        "expected_lease_revision": "1"
    });
    let renewed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}/renew",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &renew_key)
        .json(&renew_body)
        .send()
        .await
        .unwrap();
    let renewed = json_at(renewed, StatusCode::OK).await;
    assert_eq!(renewed["_replay"], "");
    assert_eq!(renewed["generation"], "1");
    assert_eq!(renewed["revision"], "2");
    assert!(renewed["expires_at"].as_str().unwrap() > original_expiry.as_str());

    let replayed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}/renew",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &renew_key)
        .json(&renew_body)
        .send()
        .await
        .unwrap();
    let replayed = json_at(replayed, StatusCode::OK).await;
    assert_eq!(replayed["_replay"], "true");
    assert_eq!(replayed["expires_at"], renewed["expires_at"]);
    assert_eq!(replayed["revision"], "2");

    let stale = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}/renew",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "ownership": {
                "attempt_id": attempt_id,
                "lease_id": lease_id,
                "generation": "2"
            },
            "expected_lease_revision": "2"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(stale, StatusCode::CONFLICT).await["error"]["code"],
        "stale_fence"
    );
    let lease_revision: i64 = sqlx::query_scalar(
        "SELECT revision FROM aw.task_leases WHERE workspace_id = $1 AND lease_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&lease_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(lease_revision, 2);
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.operations WHERE workspace_id = $1 AND operation_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&renew_key).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(receipts, 1);
    let outbox: Vec<String> = sqlx::query_scalar(
        "SELECT event_type FROM aw.outbox_events
         WHERE workspace_id = $1 AND operation_id = $2 ORDER BY event_position",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&renew_key).unwrap())
    .fetch_all(&admin)
    .await
    .unwrap();
    assert_eq!(outbox, ["lease.renewed"]);

    let polled = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/events?projection=task&task_id={task_id}&cursor={cursor}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let polled = json_at(polled, StatusCode::OK).await;
    assert!(
        polled["_content_type"]
            .as_str()
            .unwrap()
            .starts_with("application/json")
    );
    assert_eq!(polled["delivery"], "bounded_poll");
    assert_eq!(polled["live"], false);
    assert!(
        polled["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "lease.renewed")
    );
    let later = polled["resume_cursor"].as_str().unwrap().to_owned();
    let quiet = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/events?projection=task&task_id={task_id}&cursor={later}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let quiet = json_at(quiet, StatusCode::OK).await;
    assert!(
        quiet["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["type"] != "lease.renewed")
    );
    let missing = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/events?projection=task&task_id={task_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(missing, StatusCode::PRECONDITION_FAILED).await["error"]["code"],
        "precondition_required"
    );

    let checkpoint = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/checkpoints",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "ownership": {
                "attempt_id": attempt_id,
                "lease_id": lease_id,
                "generation": "1"
            },
            "expected_revision": claimed["task"]["revision"],
            "completed": ["claimed"],
            "current": "checkpoint without bytes",
            "remaining": ["recover"],
            "dirty_state": "unknown"
        }))
        .send()
        .await
        .unwrap();
    let checkpoint = json_at(checkpoint, StatusCode::CREATED).await;
    assert_eq!(checkpoint["attempt_id"], attempt_id);
    assert_eq!(checkpoint["generation"], "1");
    assert_eq!(checkpoint["completeness"], "unknown");
    assert!(checkpoint.get("git").is_none());
    assert!(checkpoint.get("artifacts").is_none());
    let bound: (String, i64) = sqlx::query_as(
        "SELECT attempt_id::text, generation FROM aw.checkpoints
         WHERE workspace_id = $1 AND checkpoint_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(checkpoint["checkpoint_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(bound.0, attempt_id);
    assert_eq!(bound.1, 1);

    let expired_claim = claim(&hub, &cookie, &csrf, &workspace, &loss_id).await;
    let expired_lease = expired_claim["lease"]["lease_id"].as_str().unwrap();
    sqlx::query(
        "UPDATE aw.task_leases AS lease
         SET issued_at = clock.stamp - interval '2 seconds',
             expires_at = clock.stamp - interval '1 second'
         FROM (SELECT clock_timestamp() AS stamp) AS clock
         WHERE lease.workspace_id = $1 AND lease.lease_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(expired_lease).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let expired_renew = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{loss_id}/leases/{expired_lease}/renew",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "ownership": {
                "attempt_id": expired_claim["lease"]["attempt_id"],
                "lease_id": expired_lease,
                "generation": "1"
            },
            "expected_lease_revision": "1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(expired_renew, StatusCode::CONFLICT).await["error"]["code"],
        "stale_fence"
    );
    let package: (String, String, String) = sqlx::query_as(
        "SELECT recovery_package_id::text, completeness, state
         FROM aw.recovery_packages WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&loss_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(package.1 == "partial" || package.1 == "unknown");
    let recovery = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{loss_id}/recovery/{}",
            hub.base, package.0
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let recovery = json_at(recovery, StatusCode::OK).await;
    assert!(recovery["completeness"] == "partial" || recovery["completeness"] == "unknown");
    assert_eq!(recovery["cause"], "lease_expired");
    assert!(recovery.get("git").is_none());
    assert!(recovery.get("artifacts").is_none());
    assert!(!recovery["missing"].as_array().unwrap().is_empty());
    assert!(
        recovery["components"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["status"] != "verified")
    );
    let artifacts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.checkpoint_artifacts art
         JOIN aw.checkpoints checkpoint ON checkpoint.workspace_id = art.workspace_id
           AND checkpoint.checkpoint_id = art.checkpoint_id
         WHERE checkpoint.workspace_id = $1 AND checkpoint.task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&loss_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(artifacts, 0);
    let ended: bool = sqlx::query_scalar(
        "SELECT ended_at IS NOT NULL FROM aw.task_attempts
         WHERE workspace_id = $1 AND attempt_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(expired_claim["lease"]["attempt_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(ended);

    let released_claim = claim(&hub, &cookie, &csrf, &workspace, &release_id).await;
    let released = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{release_id}/leases/{}/release",
            hub.base,
            released_claim["lease"]["lease_id"].as_str().unwrap()
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "ownership": {
                "attempt_id": released_claim["lease"]["attempt_id"],
                "lease_id": released_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": released_claim["task"]["revision"],
            "reason": "worker stopped"
        }))
        .send()
        .await
        .unwrap();
    let released = json_at(released, StatusCode::OK).await;
    assert_eq!(released["task"]["status"], "worker_lost");
    assert!(
        released["recovery"]["completeness"] == "partial"
            || released["recovery"]["completeness"] == "unknown"
    );
    assert!(released["recovery"].get("artifacts").is_none());
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.jobs
         WHERE workspace_id = $1 AND job_kind = 'task_recovery' AND dedup_key = $2 AND state = 'ready'",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(released_claim["lease"]["attempt_id"].as_str().unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(jobs, 1);

    let agent = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/agents", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "display_name": "Reader" }))
        .send()
        .await
        .unwrap();
    let agent_id = json_at(agent, StatusCode::CREATED).await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let issued = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/credentials",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["tasks.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    let token = json_at(issued, StatusCode::CREATED).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let hidden = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{loss_id}/recovery/{}",
            hub.base, package.0
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(hidden, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
}
