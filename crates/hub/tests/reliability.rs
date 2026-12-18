#[path = "../src/disclosure.rs"]
mod disclosure;

use std::{
    env,
    future::poll_fn,
    io::{BufRead, BufReader},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::Once,
    time::Duration,
};

use aw_application::{
    identity::IdentityStore,
    operation::OperationKind,
    task::{
        ClaimTask, EventPoll, EventSnapshot, ListTaskPage, Proof, ProofClass, TaskCollection,
        TaskConflict, TaskFailure, TaskStore,
    },
    workspace::WorkspaceStore,
};
use aw_persistence::{
    identity::IdentityAdapter,
    task::{
        TaskAdapter,
        disclosure::{Disclosure, McpErrorScope, McpReceiptLookup, McpTarget},
    },
};
use axum::body::{Body, Bytes, HttpBody};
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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

    let db = PgPool::connect(runtime_url.as_str()).await.unwrap();
    let transport_tasks = TaskAdapter::new(db.clone());
    let browser_proof = cookie.split_once('=').unwrap().1;
    let workspace_uuid = *Uuid::parse_str(&workspace).unwrap().as_bytes();
    let loss_uuid = *Uuid::parse_str(&loss_id).unwrap().as_bytes();
    let snapshot = transport_tasks
        .event_snapshot(EventSnapshot {
            proof: browser(browser_proof),
            workspace_id: workspace_uuid,
            task_id: loss_uuid,
            cursor_key: CURSOR_KEY,
        })
        .await
        .unwrap();
    let loss_snapshot: Value = serde_json::from_str(&snapshot.body_json).unwrap();
    let loss_cursor = loss_snapshot["resume_cursor"].as_str().unwrap();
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
    Transport::recovery_metadata(
        &transport_tasks,
        || EventPoll {
            proof: browser(browser_proof),
            workspace_id: workspace_uuid,
            task_id: loss_uuid,
            cursor: Some(loss_cursor.to_owned()),
            last_event_id: None,
            cursor_key: CURSOR_KEY,
        },
        &package.0,
    )
    .await;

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
            "authority": { "scopes": ["workspace.read", "tasks.read", "tasks.claim", "operations.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    let issued = json_at(issued, StatusCode::CREATED).await;
    let credential_id =
        Uuid::parse_str(issued["credential"]["credential_id"].as_str().unwrap()).unwrap();
    let token = issued["token"].as_str().unwrap().to_owned();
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

    let id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Transport").await;
    let fixture = Transport {
        admin: &admin,
        tasks: transport_tasks,
        workspace: Uuid::parse_str(&workspace).unwrap(),
        project: Uuid::parse_str(&project_id).unwrap(),
        task: Uuid::parse_str(&id).unwrap(),
        token: Proof {
            class: ProofClass::Bearer,
            hex: token,
        },
    };
    let proof = cookie.split_once('=').unwrap().1;
    let snapshot = fixture
        .tasks
        .event_snapshot(EventSnapshot {
            proof: browser(proof),
            workspace_id: *fixture.workspace.as_bytes(),
            task_id: *fixture.task.as_bytes(),
            cursor_key: CURSOR_KEY,
        })
        .await
        .unwrap();
    let snapshot: Value = serde_json::from_str(&snapshot.body_json).unwrap();
    let cursor = snapshot["resume_cursor"].as_str().unwrap();
    claim(&hub, &cookie, &csrf, &workspace, &id).await;
    fixture.browser_lock_order(proof).await;
    fixture
        .page_scope(Uuid::parse_str(&release_id).unwrap())
        .await;
    fixture.limited_page_authority(credential_id).await;
    fixture.events(&db, proof, cursor).await;
    fixture.finite_responses().await;
    let agent = Uuid::parse_str(&agent_id).unwrap();
    fixture.rejected_receipt_expiry(agent).await;
    fixture.owner_grant_expiry(agent).await;
    let unavailable_db = PgPool::connect(runtime_url.as_str()).await.unwrap();
    let pending = fixture
        .json_from(&TaskAdapter::new(unavailable_db.clone()))
        .await;
    unavailable_db.close().await;
    rejected(pending).await;
    fixture.abandoned_body(&db, credential_id).await;
    db.close().await;
}

const CURSOR_KEY: [u8; 32] = [7; 32];
const WAIT: Duration = Duration::from_secs(5);

fn browser(hex: &str) -> Proof {
    Proof {
        class: ProofClass::WebSession,
        hex: hex.to_owned(),
    }
}

async fn next(body: &mut Body) -> Option<Result<Bytes, axum::Error>> {
    timeout(WAIT, poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx)))
        .await
        .unwrap()
        .map(|r| r.map(|frame| frame.into_data().unwrap()))
}

async fn rejected(mut body: Body) {
    let err = next(&mut body).await.unwrap().unwrap_err();
    assert_eq!(err.to_string(), "protected response unavailable");
    assert!(
        next(&mut body).await.is_none(),
        "unsent frames must be discarded"
    );
}

struct Transport<'a> {
    admin: &'a PgPool,
    tasks: TaskAdapter,
    workspace: Uuid,
    project: Uuid,
    task: Uuid,
    token: Proof,
}

impl Transport<'_> {
    async fn wait_for_reader(&self, blocker: i32, statement: &str) -> i32 {
        timeout(WAIT, async {
            loop {
                let blocked: Option<i32> = sqlx::query_scalar(
                    "SELECT pid FROM pg_stat_activity WHERE datname = current_database()
                       AND $1 = ANY(pg_blocking_pids(pid)) AND query LIKE $2",
                )
                .bind(blocker)
                .bind(statement)
                .fetch_optional(self.admin)
                .await
                .unwrap();
                if let Some(pid) = blocked {
                    break pid;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("independent connection did not reach the expected lock")
    }

    async fn abandoned_body(&self, db: &PgPool, credential_id: Uuid) {
        let mut body = self.json().await;
        let mut pause = self.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE aw.projects IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *pause)
            .await
            .unwrap();
        let blocker = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *pause)
            .await
            .unwrap();
        let mut demand = Box::pin(next(&mut body));
        let reader = tokio::select! {
            frame = &mut demand => panic!("check did not suspend at the database fence: {frame:?}"),
            reader = self.wait_for_reader(blocker, "%FROM aw.projects%") => reader,
        };
        // Drop only the caller's waiter. The body retains the pending check
        // and is not polled or dropped while the independent revoke waits.
        drop(demand);
        let identity = IdentityAdapter::new(db.clone());
        let workspace = *self.workspace.as_bytes();
        let revoke = tokio::spawn(async move {
            identity
                .revoke_credential(workspace, *credential_id.as_bytes())
                .await
        });
        self.wait_for_reader(reader, "%workspace_clocks%FOR UPDATE%")
            .await;
        let receipt = timeout(WAIT, revoke)
            .await
            .expect("the database must release the abandoned read fence without a body poll")
            .unwrap()
            .unwrap();
        assert_eq!(receipt.status, "revoked");
        pause.rollback().await.unwrap();
        rejected(body).await;
    }

    async fn browser_lock_order(&self, proof: &str) {
        let mut blocker = self.admin.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid() FROM aw.web_sessions FOR SHARE")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        let tasks = self.tasks.clone();
        let claim = ClaimTask {
            proof: browser(proof),
            workspace_id: *self.workspace.as_bytes(),
            task_id: *self.task.as_bytes(),
            expected_revision: 1,
            operation_id: *Uuid::new_v4().as_bytes(),
            session_id: None,
            resources: vec![],
            recovery: false,
            override_id: None,
        };
        let pending = tokio::spawn(async move { tasks.claim_task(claim).await });
        self.wait_for_reader(pid, "%web_sessions%FOR UPDATE%").await;
        // A waiting mutation must not already own the clock, which would deadlock a frame read.
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE NOWAIT")
            .bind(self.workspace)
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        blocker.rollback().await.unwrap();
        let result = timeout(WAIT, pending).await.unwrap().unwrap();
        assert_eq!(
            result.unwrap().status,
            409,
            "stale claim should reach the normal revision check"
        );
    }

    fn poll(&self, proof: &str, cursor: &str) -> EventPoll {
        EventPoll {
            proof: browser(proof),
            workspace_id: *self.workspace.as_bytes(),
            task_id: *self.task.as_bytes(),
            cursor: Some(cursor.to_owned()),
            last_event_id: None,
            cursor_key: CURSOR_KEY,
        }
    }

    async fn stream(&self, proof: &str, cursor: &str) -> Body {
        let batch = self
            .tasks
            .prepare_event_frames(self.poll(proof, cursor))
            .await
            .unwrap();
        assert!(batch.events.len() >= 2);
        let response = disclosure::event_stream(batch).unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        assert!(!response.headers().contains_key("content-length"));
        response.into_body()
    }

    async fn recovery_metadata(
        tasks: &TaskAdapter,
        command: impl Fn() -> EventPoll,
        package: &str,
    ) {
        let json = tasks.poll_events(command()).await.unwrap();
        let json: Value = serde_json::from_str(&json.body_json).unwrap();
        assert_eq!(json["delivery"], "bounded_poll");
        assert_eq!(json["live"], false);
        assert!(json["events"].as_array().unwrap().iter().any(|event| {
            event["type"] == "recovery.changed"
                && event["aggregate"]["id"] == package
                && event["aggregate"]["revision"] == "1"
        }));
        let prepared = tasks.prepare_event_frames(command()).await.unwrap();
        assert!(
            !prepared.events.is_empty(),
            "authorized task/lease events remain visible"
        );
        let mut body = disclosure::event_stream(prepared).unwrap().into_body();
        let mut count = 0;
        while let Some(frame) = next(&mut body).await {
            let bytes = frame.unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(!text.contains(package) && !text.contains("recovery.changed"));
            let event: Value = serde_json::from_str(text.split_once("data: ").unwrap().1).unwrap();
            assert_ne!(event["aggregate"]["kind"], "recovery");
            count += 1;
        }
        assert!(count > 0);
    }

    async fn page(&self, proof: &Proof, reviews: bool) -> Result<Body, TaskFailure> {
        let target = if reviews {
            TaskCollection::Reviews {
                task_id: *self.task.as_bytes(),
            }
        } else {
            TaskCollection::Tasks {
                project_id: Some(*self.project.as_bytes()),
                status: None,
                agent_id: None,
                oldest: false,
            }
        };
        let (json, guard) = self
            .tasks
            .list_task_page(ListTaskPage {
                proof: Proof {
                    class: proof.class,
                    hex: proof.hex.clone(),
                },
                workspace_id: *self.workspace.as_bytes(),
                target,
                limit: 200,
                cursor: None,
                cursor_key: CURSOR_KEY,
                incarnation: [4; 16],
            })
            .await?;
        let response = disclosure::page_json(guard, json.into());
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response.headers().contains_key("content-length"));
        Ok(response.into_body())
    }

    async fn page_scope(&self, child: Uuid) {
        let set_parent =
            |parent: Option<Uuid>| {
                sqlx::query(
            "UPDATE aw.tasks SET parent_task_id = $3 WHERE workspace_id = $1 AND task_id = $2"
        ).bind(self.workspace).bind(child).bind(parent).execute(self.admin)
            };
        set_parent(Some(self.task)).await.unwrap();
        let mut task_page = self.page(&self.token, false).await.unwrap();
        let rows: Value =
            serde_json::from_slice(&next(&mut task_page).await.unwrap().unwrap()).unwrap();
        let linked = |rows: &Value| {
            rows["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["task_id"] == child.to_string())
                .unwrap()
                .get("parent_task_id")
                .cloned()
        };
        assert_eq!(linked(&rows), Some(json!(self.task)));
        let visible = |row: &&Value| row["task_id"] == self.task.to_string();
        let task = rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(visible)
            .unwrap();
        assert!(task["author"].is_null() && task["assigned_principal_id"].is_null());
        let tasks = self.page(&self.token, false).await.unwrap();
        let reviews = self.page(&self.token, true).await.unwrap();

        // Unsupported task-level policy is not readable, even for an otherwise
        // visible project. Already prepared bytes must not survive a scope change.
        let set_scope = |value: Value| {
            sqlx::query(
                "UPDATE aw.tasks SET task_scope = $3 WHERE workspace_id = $1 AND task_id = $2",
            )
            .bind(self.workspace)
            .bind(self.task)
            .bind(value)
            .execute(self.admin)
        };
        set_scope(json!({"restricted": true})).await.unwrap();
        rejected(tasks).await;
        rejected(reviews).await;
        assert!(matches!(
            self.page(&self.token, true).await,
            Err(TaskFailure::NotFound)
        ));
        let mut filtered = self.page(&self.token, false).await.unwrap();
        let rows: Value =
            serde_json::from_slice(&next(&mut filtered).await.unwrap().unwrap()).unwrap();
        assert!(
            rows["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(visible)
                .is_none()
        );
        assert_eq!(linked(&rows), None);
        set_scope(json!({})).await.unwrap();
        set_parent(None).await.unwrap();
    }

    async fn limited_page_authority(&self, token: Uuid) {
        // A narrow fixture ceiling must never be treated as a workspace-wide
        // action list. Restore the original synthetic policy for the remaining checks.
        let original: Value = sqlx::query_scalar(
            "SELECT permission_ceiling FROM aw.api_tokens WHERE workspace_id = $1 AND api_token_id = $2"
        ).bind(self.workspace).bind(token).fetch_one(self.admin).await.unwrap();
        let ceiling = |policy: Value| {
            sqlx::query(
            "UPDATE aw.api_tokens SET permission_ceiling = $3 WHERE workspace_id = $1 AND api_token_id = $2"
        ).bind(self.workspace).bind(token).bind(policy).execute(self.admin)
        };
        let tasks = self.page(&self.token, false).await.unwrap();
        let reviews = self.page(&self.token, true).await.unwrap();
        let mut limited = original.clone();
        limited["task_ids"] = json!([]);
        ceiling(limited).await.unwrap();
        for target in [false, true] {
            assert!(matches!(
                self.page(&self.token, target).await,
                Err(TaskFailure::PermissionDenied)
            ));
        }
        rejected(tasks).await;
        rejected(reviews).await;
        ceiling(original).await.unwrap();
    }

    async fn events(&self, db: &PgPool, proof: &str, cursor: &str) {
        let idle = || {
            sqlx::query_scalar::<_, String>("SELECT idle_expires_at::text FROM aw.web_sessions")
                .fetch_one(self.admin)
        };
        let before = idle().await.unwrap();
        let mut body = self.stream(proof, cursor).await;
        let first = next(&mut body).await.unwrap().unwrap();
        let text = std::str::from_utf8(&first).unwrap();
        assert!(text.starts_with("event: aw.event\nid: ") && text.ends_with("\n\n"));
        let event: Value = serde_json::from_str(text.split_once("data: ").unwrap().1).unwrap();
        assert_eq!(event["aggregate"]["id"], self.task.to_string());
        assert!(event.get("actor").is_none() && event.get("operation_id").is_none());
        let id = text.lines().nth(1).unwrap().strip_prefix("id: ").unwrap();
        let resumed = self
            .tasks
            .prepare_event_frames(self.poll(proof, id))
            .await
            .unwrap();
        assert_eq!(resumed.events[0].1["aggregate"]["kind"], "lease");
        assert_eq!(
            before,
            idle().await.unwrap(),
            "passive delivery must not extend a session"
        );

        // Keep the accepted bytes and the body alive, but stop polling. Neither
        // can keep a session lock. A refresh invalidates the old proof in place.
        let page = self.page(&browser(proof), false).await.unwrap();
        let review_page = self.page(&browser(proof), true).await.unwrap();
        let identity = IdentityAdapter::new(db.clone());
        let fresh = timeout(WAIT, identity.refresh(proof))
            .await
            .unwrap()
            .unwrap();
        rejected(body).await;
        rejected(page).await;
        rejected(review_page).await;
        assert!(text.contains("aw.event"));
        let after = self.stream(&fresh.proof_hex, cursor).await;
        identity.logout(&fresh.proof_hex).await.unwrap();
        rejected(after).await;
    }

    async fn disclosure_from(&self, tasks: &TaskAdapter) -> Disclosure {
        tasks
            .admit_mcp(self.workspace, &self.token)
            .await
            .unwrap()
            .for_mcp(McpTarget::Task {
                task_id: self.task,
                project_id: self.project,
            })
    }

    async fn disclosure(&self) -> Disclosure {
        self.disclosure_from(&self.tasks).await
    }

    async fn json(&self) -> Body {
        self.json_from(&self.tasks).await
    }

    async fn json_from(&self, tasks: &TaskAdapter) -> Body {
        let bytes = Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"result":{"data":"private"}}"#);
        let response = disclosure::json(self.disclosure_from(tasks).await, bytes).unwrap();
        assert_eq!(response.headers()["content-type"], "application/json");
        assert!(!response.headers().contains_key("content-length"));
        response.into_body()
    }

    async fn rejected_receipt(&self, agent: Uuid) -> Uuid {
        let operation = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.operations
                (workspace_id, actor_principal_id, operation_id, operation_kind, request_fingerprint,
                 target_type, target_id, outcome, response_status, response_body,
                 completed_at, result_expires_at)
             VALUES ($1, $2, $3, $4, $5, 'task', $6, 'rejected', 409, $7,
                     clock_timestamp() - interval '2 minutes', clock_timestamp() + interval '1 minute')",
        )
        .bind(self.workspace)
        .bind(agent)
        .bind(operation)
        .bind(OperationKind::ClaimTask.as_str())
        .bind([0_u8; 32].as_slice())
        .bind(self.task)
        .bind(json!({"error": {"code": "revision_conflict"}}))
        .execute(self.admin)
        .await
        .unwrap();
        operation
    }

    fn rejected_receipt_scope(&self, operation_id: Uuid, rejection: TaskConflict) -> McpErrorScope {
        McpErrorScope::StoredRejection {
            operation_id,
            task_id: self.task,
            kind: OperationKind::ClaimTask,
            rejection,
        }
    }

    async fn rejected_receipt_expiry(&self, agent: Uuid) {
        let operation = self.rejected_receipt(agent).await;
        let admission = self
            .tasks
            .admit_mcp(self.workspace, &self.token)
            .await
            .unwrap();
        let scope = self.rejected_receipt_scope(operation, TaskConflict::Revision);
        let different_code = self.rejected_receipt_scope(operation, TaskConflict::Claim);
        assert!(matches!(
            admission.bind_mcp_error(different_code).await,
            Err(TaskFailure::NotFound)
        ));
        let target = admission.bind_mcp_error(scope).await.unwrap();
        let bytes = Bytes::from_static(br#"{"error":{"code":"revision_conflict"}}"#);
        let response = || {
            disclosure::json(admission.clone().for_mcp(target), bytes.clone())
                .unwrap()
                .into_body()
        };
        let mut live = response();
        assert_eq!(next(&mut live).await.unwrap().unwrap(), bytes);
        let pending = response();
        let lookup = || {
            admission.bind_mcp_lookup(
                operation,
                self.task,
                self.project,
                OperationKind::ClaimTask.as_str(),
            )
        };
        let McpReceiptLookup::Live(receipt) = lookup().await.unwrap() else {
            panic!("unexpired lookup must prepare a live receipt");
        };
        let lookup_body = disclosure::json(
            admission.clone().for_mcp(receipt),
            Bytes::from_static(br#"{"data":{"status":"rejected"}}"#),
        )
        .unwrap()
        .into_body();
        // Expire only the stored outcome between preparation and transport.
        // No compaction, permission change, credential revoke or epoch shift.
        let updated = sqlx::query(
            "UPDATE aw.operations SET result_expires_at = clock_timestamp() - interval '1 second'
             WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3
               AND compacted_at IS NULL AND response_body IS NOT NULL",
        )
        .bind(self.workspace)
        .bind(agent)
        .bind(operation)
        .execute(self.admin)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
        rejected(pending).await;
        // A prepared success is discarded, not converted after serialization.
        rejected(lookup_body).await;
        assert!(matches!(
            lookup().await.unwrap(),
            McpReceiptLookup::Expired(_)
        ));
        assert!(matches!(
            admission.bind_mcp_error(scope).await,
            Err(TaskFailure::NotFound)
        ));
    }

    async fn owner_grant_expiry(&self, agent: Uuid) {
        let owner: Uuid = sqlx::query_scalar(
            "SELECT owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
        )
        .bind(self.workspace).bind(agent).fetch_one(self.admin).await.unwrap();
        let direct: Uuid = sqlx::query_scalar(
            "INSERT INTO aw.project_grants (workspace_id, grant_id, project_id, principal_id,
             granted_by_principal_id, permission_scope, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())
             RETURNING grant_id",
        )
        .bind(self.workspace)
        .bind(Uuid::new_v4())
        .bind(self.project)
        .bind(agent)
        .bind(owner)
        .bind(json!({"scopes": ["tasks.read", "tasks.claim"]}))
        .fetch_one(self.admin)
        .await
        .unwrap();
        let owner_grant: Uuid = sqlx::query_scalar(
            "SELECT grant_id FROM aw.project_grants WHERE workspace_id = $1
               AND project_id = $2 AND principal_id = $3",
        )
        .bind(self.workspace)
        .bind(self.project)
        .bind(owner)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let epoch = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT authz_epoch FROM aw.workspace_clocks WHERE workspace_id = $1",
            )
            .bind(self.workspace)
            .fetch_one(self.admin)
        };
        let before = epoch().await.unwrap();

        let admission = self
            .tasks
            .admit_mcp(self.workspace, &self.token)
            .await
            .unwrap();
        let operation = self.rejected_receipt(agent).await;
        let scope = self.rejected_receipt_scope(operation, TaskConflict::Revision);
        let bytes = Bytes::from_static(br#"{"error":{"code":"revision_conflict"}}"#);
        let target = admission.bind_mcp_error(scope).await.unwrap();
        let response = || {
            disclosure::json(admission.clone().for_mcp(target), bytes.clone())
                .unwrap()
                .into_body()
        };
        let mut visible = response();
        assert_eq!(next(&mut visible).await.unwrap().unwrap(), bytes);
        let concealed_error = response();
        let concealed_success = self.json().await;
        let tasks = self.page(&self.token, false).await.unwrap();
        let reviews = self.page(&self.token, true).await.unwrap();

        let list = |cursor| {
            self.tasks.list_task_page(ListTaskPage {
                proof: Proof {
                    class: self.token.class,
                    hex: self.token.hex.clone(),
                },
                workspace_id: *self.workspace.as_bytes(),
                target: TaskCollection::Tasks {
                    project_id: None,
                    status: None,
                    agent_id: None,
                    oldest: false,
                },
                limit: 1,
                cursor,
                cursor_key: CURSOR_KEY,
                incarnation: [4; 16],
            })
        };
        let (first, gate) = list(None).await.unwrap();
        let first = gate.handoff(|| first).await.unwrap();
        let page: Value = serde_json::from_str(&first).unwrap();
        let cursor = page["next_cursor"].as_str().unwrap().to_owned();
        assert!(list(Some(cursor.clone())).await.is_ok());

        // A structured project grant is also not a flat permission grant.
        let restricted = self.page(&self.token, true).await.unwrap();
        let grant = |scope: Value| {
            sqlx::query(
            "UPDATE aw.project_grants SET permission_scope = $3 WHERE workspace_id = $1 AND grant_id = $2"
        ).bind(self.workspace).bind(direct).bind(scope).execute(self.admin)
        };
        grant(json!({"scopes":["tasks.read", "tasks.claim"], "task_ids":[]}))
            .await
            .unwrap();
        rejected(restricted).await;
        assert!(matches!(
            self.page(&self.token, true).await,
            Err(TaskFailure::NotFound)
        ));
        grant(json!({"scopes":["tasks.read", "tasks.claim"]}))
            .await
            .unwrap();

        // Fixture deadline only, with no authz epoch change or revoke operation.
        sqlx::query(
            "UPDATE aw.project_grants SET expires_at = clock_timestamp() + interval '100 milliseconds'
              WHERE workspace_id = $1 AND grant_id = $2",
        ).bind(self.workspace).bind(owner_grant).execute(self.admin).await.unwrap();
        timeout(WAIT, async {
            loop {
                let due: bool = sqlx::query_scalar(
                    "SELECT expires_at <= clock_timestamp() FROM aw.project_grants
                     WHERE workspace_id = $1 AND grant_id = $2",
                )
                .bind(self.workspace)
                .bind(owner_grant)
                .fetch_one(self.admin)
                .await
                .unwrap();
                if due {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(epoch().await.unwrap(), before);
        let agent_grant_live: bool = sqlx::query_scalar(
            "SELECT expires_at IS NULL AND revoked_at IS NULL FROM aw.project_grants
               WHERE workspace_id = $1 AND grant_id = $2",
        )
        .bind(self.workspace)
        .bind(direct)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(agent_grant_live);
        rejected(concealed_error).await;
        rejected(concealed_success).await;
        // A previously valid workspace-wide continuation cannot silently cross
        // the owner's grant expiry, even though the workspace epoch is unchanged.
        assert!(matches!(
            list(Some(cursor)).await,
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));
        rejected(tasks).await;
        rejected(reviews).await;
        assert!(matches!(
            self.page(&self.token, false).await,
            Err(TaskFailure::NotFound)
        ));

        sqlx::query("UPDATE aw.project_grants SET expires_at = NULL WHERE workspace_id = $1 AND grant_id = $2")
            .bind(self.workspace).bind(owner_grant).execute(self.admin).await.unwrap();
    }

    async fn finite_responses(&self) {
        let mut accepted = self.json().await;
        let first = next(&mut accepted).await.unwrap().unwrap();
        assert!(next(&mut accepted).await.is_none());
        let stale = self.json().await;
        sqlx::query(
            "UPDATE aw.workspace_clocks SET authz_epoch = authz_epoch + 1 WHERE workspace_id = $1",
        )
        .bind(self.workspace)
        .execute(self.admin)
        .await
        .unwrap();
        rejected(stale).await;
        assert!(std::str::from_utf8(&first).unwrap().contains("private"));

        // No epoch bump. Check project visibility and the agent owner's global authority directly.
        let archived = self.json().await;
        admin_stmt(
            self.admin,
            "UPDATE aw.projects SET archived_at = clock_timestamp()",
        )
        .await;
        rejected(archived).await;
        admin_stmt(self.admin, "UPDATE aw.projects SET archived_at = NULL").await;
        let disabled = self.json().await;
        admin_stmt(
            self.admin,
            "UPDATE aw.human_users SET disabled_at = clock_timestamp()",
        )
        .await;
        rejected(disabled).await;
        admin_stmt(self.admin, "UPDATE aw.human_users SET disabled_at = NULL").await;

        // Test-only pause inside the synchronous handoff decision. Both authority
        // and workspace must still exclude independent revocations at this point.
        let guard = self.disclosure().await;
        guard
            .handoff(|| {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current()
                        .block_on(timeout(WAIT, async {
                            for sql in [
                                "SELECT 1 FROM aw.workspace_clocks FOR UPDATE NOWAIT",
                                "SELECT 1 FROM aw.api_tokens FOR UPDATE NOWAIT",
                                "SELECT 1 FROM aw.human_users FOR UPDATE NOWAIT",
                            ] {
                                let failure =
                                    sqlx::query(sql).fetch_all(self.admin).await.unwrap_err();
                                assert_eq!(
                                    failure.as_database_error().unwrap().code().as_deref(),
                                    Some("55P03")
                                );
                            }
                        }))
                        .unwrap();
                });
            })
            .await
            .unwrap();

        // A token that expires while the gate waits must fail even if the initial
        // credential lookup succeeded and the epoch never changed.
        let expiring = self.json().await;
        sqlx::query(
            "UPDATE aw.api_tokens SET expires_at = clock_timestamp() + interval '2 seconds'",
        )
        .execute(self.admin)
        .await
        .unwrap();
        let mut pause = self.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE aw.project_grants IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *pause)
            .await
            .unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *pause)
            .await
            .unwrap();
        let pending = tokio::spawn(rejected(expiring));
        self.wait_for_reader(pid, "%FROM aw.project_grants%").await;
        while !sqlx::query_scalar::<_, bool>(
            "SELECT expires_at <= clock_timestamp() FROM aw.api_tokens",
        )
        .fetch_one(self.admin)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        pause.rollback().await.unwrap();
        pending.await.unwrap();
        admin_stmt(
            self.admin,
            "UPDATE aw.api_tokens SET expires_at = created_at + interval '1 day'",
        )
        .await;
    }
}
