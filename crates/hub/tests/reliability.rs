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
    identity::{IdentityStore, Login},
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
        LeaseExpiryScan, TaskAdapter,
        disclosure::{Disclosure, McpErrorScope, McpReceiptLookup, McpTarget},
    },
};
use axum::body::{Body, Bytes, HttpBody};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use tokio::time::timeout;
use uuid::Uuid;

const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const ORIGIN: &str = "https://hub.example.test";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
static DB_SERIALIZE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

fn random_key() -> [u8; 32] {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("OS randomness for disposable fixture");
    bytes
}

fn random_secret() -> String {
    random_key()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn bootstrap_digest(secret: &str) -> String {
    let mut sha = Sha256::new();
    sha.update(b"aw/bootstrap/v1\0");
    sha.update(secret.as_bytes());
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
    async fn launch(database: &str, setup_secret: &str) -> Self {
        let mut child = RunningChild(Some(
            command(&["serve"])
                .env(RUNTIME_DSN, database)
                .env(LISTEN_ADDR, "127.0.0.1:0")
                .env(
                    "AW_HUB_BOOTSTRAP_SECRET_DIGEST",
                    bootstrap_digest(setup_secret),
                )
                .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
                .env("AW_HUB_CSRF_HMAC_KEY", random_secret())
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
    let _db_guard = DB_SERIALIZE.lock().await;
    let fixture = env::var(ADMIN_DSN).expect("provide the dedicated disposable test database URL");
    let url = reqwest::Url::parse(&fixture).unwrap();
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(url.path(), "/aw_foundation_test");
    assert_eq!(url.username(), "aw_foundation_admin");
    // Verify the disposable CI fixture marker; the DSN is supplied by the runner.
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
    // Unique, expiring logins avoid changing the shared CI roles used by other
    // harnesses. Passwords are bound as data, not interpolated into SQL text.
    let migration_role = format!("aw_fixture_migrate_{}", Uuid::new_v4().simple());
    let runtime_role = format!("aw_fixture_runtime_{}", Uuid::new_v4().simple());
    let migration_password = random_secret();
    let runtime_password = random_secret();
    let mut setup = admin.begin().await.expect("begin disposable role setup");
    let prepared = sqlx::query(
        "SELECT length(set_config('aw.fixture_migration_password', $1, true)),
                length(set_config('aw.fixture_runtime_password', $2, true))",
    )
    .bind(&migration_password)
    .bind(&runtime_password)
    .execute(&mut *setup)
    .await;
    assert!(prepared.is_ok(), "configure disposable role credentials");
    // Only UUID-derived SQL identifiers are interpolated; the database quotes
    // the secret settings when issuing CREATE ROLE.
    let roles = format!(
        "DO $fixture$ BEGIN
            EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L VALID UNTIL %L',
                '{migration_role}', current_setting('aw.fixture_migration_password'),
                clock_timestamp() + interval '30 minutes');
            EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L VALID UNTIL %L',
                '{runtime_role}', current_setting('aw.fixture_runtime_password'),
                clock_timestamp() + interval '30 minutes');
        END $fixture$;
        GRANT CREATE ON DATABASE aw_foundation_test TO {migration_role};
        GRANT CREATE ON SCHEMA public TO {migration_role};",
    );
    let created = sqlx::raw_sql(AssertSqlSafe(roles))
        .execute(&mut *setup)
        .await;
    assert!(created.is_ok(), "create expiring disposable roles");
    setup.commit().await.expect("commit disposable role setup");

    let mut migration_url = url.clone();
    migration_url.set_username(&migration_role).unwrap();
    migration_url
        .set_password(Some(&migration_password))
        .unwrap();
    let mut runtime_url = url.clone();
    runtime_url.set_username(&runtime_role).unwrap();
    runtime_url.set_password(Some(&runtime_password)).unwrap();
    migrate(migration_url.as_str());
    let privileges = format!(
        "GRANT USAGE ON SCHEMA aw TO {runtime_role};
         GRANT SELECT ON public._sqlx_migrations TO {runtime_role};
         GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter
            TO {runtime_role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO {runtime_role};",
    );
    sqlx::raw_sql(AssertSqlSafe(privileges))
        .execute(&admin)
        .await
        .expect("grant disposable runtime access");

    let setup_secret = random_secret();
    let owner_password = random_secret();
    let cursor_key = random_key();
    let hub = Hub::launch(runtime_url.as_str(), &setup_secret).await;
    let expires = credential_expiry();
    let created = hub
        .client
        .post(format!("{}/v1/auth/bootstrap", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "setup_secret": setup_secret,
            "email": "owner@example.test",
            "password": owner_password,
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

    async fn checkpoint_response(response: reqwest::Response, status: StatusCode) -> Value {
        let actual = response.status();
        let body = response.text().await.unwrap();
        assert_eq!(actual, status, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    let checkpoints_uri = |workspace: &str, task: &str| {
        format!(
            "{}/v1/workspaces/{workspace}/tasks/{task}/checkpoints",
            hub.base
        )
    };
    let checkpoints = checkpoints_uri(&workspace, &task_id);
    let save_checkpoint = |revision: Value, progress: &str, dirty_state: &str, blocker: Value| {
        hub.client
            .post(&checkpoints)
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
                "expected_revision": revision,
                "completed": ["claimed"],
                "current": progress,
                "remaining": ["recover"],
                "dirty_state": dirty_state,
                "blocker": blocker,
            }))
            .send()
    };
    let checkpoint = checkpoint_response(
        save_checkpoint(
            claimed["task"]["revision"].clone(),
            "checkpoint without bytes",
            "unknown",
            Value::Null,
        )
        .await
        .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(checkpoint["attempt_id"], attempt_id);
    assert_eq!(checkpoint["generation"], "1");
    assert_eq!(checkpoint["completeness"], "unknown");
    assert!(checkpoint.get("git").is_none());
    assert!(checkpoint.get("artifacts").is_none());
    let workspace_id = Uuid::parse_str(&workspace).unwrap();
    let bound: (String, i64, i64) = sqlx::query_as(
        "SELECT c.attempt_id::text, c.generation, t.revision
         FROM aw.checkpoints c JOIN aw.tasks t USING (workspace_id, task_id)
         WHERE c.workspace_id = $1 AND c.checkpoint_id = $2",
    )
    .bind(workspace_id)
    .bind(Uuid::parse_str(checkpoint["checkpoint_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(bound.0, attempt_id);
    assert_eq!(bound.1, 1);
    let newer = checkpoint_response(
        save_checkpoint(
            json!(bound.2.to_string()),
            "identified work that needs recovery",
            "unavailable",
            json!("missing bytes"),
        )
        .await
        .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(newer["revision"], "2");
    assert_eq!(newer["completeness"], "partial");
    let mut expected = [newer, checkpoint];
    for row in &mut expected {
        assert!(row["author"].is_object());
        row["author"] = Value::Null;
    }
    let get_checkpoints = |path: &str| {
        hub.client
            .get(path)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &cookie)
            .send()
    };
    let first_uri = format!("{checkpoints}?limit=1");
    let first = get_checkpoints(&first_uri).await.unwrap();
    assert_eq!(first.headers()["cache-control"], "no-store");
    let first = checkpoint_response(first, StatusCode::OK).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    assert_eq!(first["items"], json!([expected[0]]));
    let continuation = format!("{first_uri}&page_cursor={cursor}");
    assert_eq!(
        checkpoint_response(
            get_checkpoints(&continuation).await.unwrap(),
            StatusCode::OK
        )
        .await,
        json!({"items": [expected[1]], "next_cursor": null}),
    );
    assert_eq!(
        checkpoint_response(get_checkpoints(&checkpoints).await.unwrap(), StatusCode::OK).await,
        json!({"items": expected, "next_cursor": null}),
    );
    // Single read: the listed projection, bound to the path task.
    let checkpoint_uri = |task: &str, checkpoint: &str| {
        format!("{}/{checkpoint}", checkpoints_uri(&workspace, task))
    };
    let checkpoint_id = expected[1]["checkpoint_id"].as_str().unwrap().to_owned();
    let detail_uri = checkpoint_uri(&task_id, &checkpoint_id);
    for row in &expected {
        let uri = checkpoint_uri(&task_id, row["checkpoint_id"].as_str().unwrap());
        let response = get_checkpoints(&uri).await.unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(&checkpoint_response(response, StatusCode::OK).await, row);
    }
    for path in [
        checkpoint_uri(&release_id, &checkpoint_id),
        checkpoint_uri(&Uuid::new_v4().to_string(), &checkpoint_id),
        checkpoint_uri(&task_id, &Uuid::new_v4().to_string()),
    ] {
        let response = get_checkpoints(&path).await.unwrap();
        assert_eq!(
            checkpoint_response(response, StatusCode::NOT_FOUND).await["error"]["code"],
            "not_found",
            "{path}"
        );
    }
    let response = get_checkpoints(&format!("{detail_uri}?limit=1"))
        .await
        .unwrap();
    assert_eq!(
        checkpoint_response(response, StatusCode::BAD_REQUEST).await["error"]["code"],
        "invalid_request",
    );
    let empty_uri = checkpoints_uri(&workspace, &release_id);
    assert_eq!(
        checkpoint_response(get_checkpoints(&empty_uri).await.unwrap(), StatusCode::OK).await,
        json!({"items": [], "next_cursor": null}),
    );
    for path in [
        format!("{empty_uri}?limit=1&page_cursor={cursor}"),
        format!("{checkpoints}?limit=2&page_cursor={cursor}"),
    ] {
        assert_eq!(
            checkpoint_response(
                get_checkpoints(&path).await.unwrap(),
                StatusCode::BAD_REQUEST
            )
            .await["error"]["code"],
            "cursor_invalid",
        );
    }
    let task_uuid = Uuid::parse_str(&task_id).unwrap();
    let set_task_scope = |scope: Value| {
        sqlx::query("UPDATE aw.tasks SET task_scope = $3 WHERE workspace_id = $1 AND task_id = $2")
            .bind(workspace_id)
            .bind(task_uuid)
            .bind(scope)
            .execute(&admin)
    };
    set_task_scope(json!({"restricted": true})).await.unwrap();
    for path in [
        checkpoints.clone(),
        detail_uri.clone(),
        checkpoints_uri(&workspace, &Uuid::new_v4().to_string()),
    ] {
        let response = get_checkpoints(&path).await.unwrap();
        assert_eq!(
            checkpoint_response(response, StatusCode::NOT_FOUND).await["error"]["code"],
            "not_found"
        );
    }
    set_task_scope(json!({})).await.unwrap();
    assert_eq!(
        hub.client
            .get(&checkpoints)
            .header("X-AW-Version", "1.0")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );
    sqlx::query(
        "UPDATE aw.workspace_clocks SET authz_epoch = authz_epoch + 1 WHERE workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(&admin)
    .await
    .unwrap();
    assert_eq!(
        checkpoint_response(
            get_checkpoints(&continuation).await.unwrap(),
            StatusCode::CONFLICT
        )
        .await["error"]["code"],
        "scope_changed",
    );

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
            cursor_key,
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
    // A second serving Hub starts with overdue work. Observe only through
    // the fixture database until one of the Hubs commits the loss.
    let replica = Hub::launch(runtime_url.as_str(), &setup_secret).await;
    let workspace_key = Uuid::from_bytes(workspace_uuid);
    let task_key = Uuid::from_bytes(loss_uuid);
    timeout(Duration::from_secs(20), async {
        loop {
            let lost: bool = sqlx::query_scalar(
                "SELECT t.state = 'worker_lost' AND t.current_recovery_id IS NOT NULL
                        AND l.state = 'expired' AND l.ended_at >= l.expires_at
                 FROM aw.tasks t JOIN aw.task_leases l USING (workspace_id, task_id)
                 WHERE t.workspace_id = $1 AND t.task_id = $2 AND l.lease_id = $3",
            )
            .bind(workspace_key)
            .bind(task_key)
            .bind(Uuid::parse_str(expired_lease).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
            if lost {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Hub must expire the lease without a client request");
    drop(replica);
    assert_eq!(
        transport_tasks
            .expire_due_leases(&mut LeaseExpiryScan::default())
            .await
            .unwrap(),
        0
    );
    let fresh: bool = sqlx::query_scalar(
        "SELECT state = 'active' AND ended_at IS NULL AND expires_at > clock_timestamp()
         FROM aw.task_leases WHERE workspace_id = $1 AND lease_id = $2",
    )
    .bind(workspace_key)
    .bind(Uuid::parse_str(&lease_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(fresh, "the renewed lease must remain active");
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
    assert_eq!(package.2, "blocked");
    let reclaim = transport_tasks
        .claim_task(ClaimTask {
            proof: browser(browser_proof),
            workspace_id: workspace_uuid,
            task_id: loss_uuid,
            expected_revision: 3,
            operation_id: *Uuid::new_v4().as_bytes(),
            session_id: None,
            resources: vec![],
            recovery: false,
            override_id: None,
        })
        .await
        .unwrap();
    assert_eq!(reclaim.status, 409);
    let denial: Value = serde_json::from_str(&reclaim.body_json).unwrap();
    assert_eq!(denial["error"]["code"], "recovery_blocked");
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM aw.recovery_packages
                 WHERE workspace_id = $1 AND task_id = $2),
                (SELECT count(*) FROM aw.jobs
                 WHERE workspace_id = $1 AND job_kind = 'task_recovery' AND dedup_key = $3),
                (SELECT count(*) FROM aw.audit_records
                 WHERE workspace_id = $1 AND target_id = $2 AND action = 'lease.expired')",
    )
    .bind(workspace_key)
    .bind(task_key)
    .bind(expired_claim["lease"]["attempt_id"].as_str().unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1));
    let facts: Vec<(i64, String, Uuid, bool)> = sqlx::query_as(
        "SELECT e.event_position, e.event_type, e.aggregate_id,
                a.audit_id IS NOT NULL AND a.source_kind = 'hub_maintenance'
                AND a.actor_principal_id IS NULL AND a.operation_id IS NULL
                AND e.actor_principal_id IS NULL AND e.operation_id IS NULL
         FROM aw.outbox_events e
         LEFT JOIN aw.audit_records a USING (workspace_id, correlation_id)
         WHERE e.workspace_id = $1 AND e.aggregate_id IN ($2, $3, $4)
           AND e.event_type IN ('lease.expired', 'task.worker_lost', 'recovery.changed')
         ORDER BY e.event_position",
    )
    .bind(workspace_key)
    .bind(task_key)
    .bind(Uuid::parse_str(expired_lease).unwrap())
    .bind(Uuid::parse_str(&package.0).unwrap())
    .fetch_all(&admin)
    .await
    .unwrap();
    assert_eq!(facts.len(), 3);
    for (index, (kind, id)) in [
        ("lease.expired", expired_lease),
        ("task.worker_lost", loss_id.as_str()),
        ("recovery.changed", package.0.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            facts[index],
            (
                facts[0].0 + index as i64,
                kind.to_owned(),
                Uuid::parse_str(id).unwrap(),
                true
            )
        );
    }
    Transport::recovery_metadata(
        &transport_tasks,
        || EventPoll {
            proof: browser(browser_proof),
            workspace_id: workspace_uuid,
            task_id: loss_uuid,
            cursor: Some(loss_cursor.to_owned()),
            last_event_id: None,
            cursor_key,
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
    let summaries = format!(
        "{}/v1/workspaces/{workspace}/tasks/{release_id}/recovery",
        hub.base
    );
    let index = hub
        .client
        .get(&summaries)
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(index.headers()["cache-control"], "no-store");
    let index = json_at(index, StatusCode::OK).await;
    assert!(index["next_cursor"].is_null());
    let summaries_read = index["items"].as_array().unwrap();
    assert_eq!(summaries_read.len(), 1);
    let summary = &summaries_read[0];
    for key in [
        "recovery_id",
        "task_id",
        "attempt_id",
        "revision",
        "status",
        "completeness",
        "cause",
        "missing",
        "created_at",
    ] {
        assert_eq!(summary[key], released["recovery"][key], "{key}");
    }
    assert_eq!(summary.as_object().unwrap().len(), 9);
    let unauthenticated = hub
        .client
        .get(&summaries)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let empty = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/recovery",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let empty = json_at(empty, StatusCode::OK).await;
    assert_eq!(empty["items"], json!([]));
    assert!(empty["next_cursor"].is_null());
    let invalid_cursor = hub
        .client
        .get(format!(
            "{summaries}?page_cursor=invalid-cursor-external-value"
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let invalid_cursor = json_at(invalid_cursor, StatusCode::BAD_REQUEST).await;
    assert_eq!(invalid_cursor["error"]["code"], "cursor_invalid");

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

    let owner_principal: Uuid = sqlx::query_scalar(
        "SELECT principal_id FROM aw.memberships
         WHERE workspace_id = $1 AND role = 'owner' AND removed_at IS NULL",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    let handoff_id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Handoff").await;
    let handoff_claim = claim(&hub, &cookie, &csrf, &workspace, &handoff_id).await;
    let handoff_checkpoint = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}/checkpoints",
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
                "attempt_id": handoff_claim["lease"]["attempt_id"],
                "lease_id": handoff_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": handoff_claim["task"]["revision"],
            "completed": ["claimed"],
            "current": "ready to hand off",
            "remaining": ["replacement claim"],
            "dirty_state": "unknown"
        }))
        .send()
        .await
        .unwrap();
    let handoff_checkpoint = json_at(handoff_checkpoint, StatusCode::CREATED).await;
    let handoff_task = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let handoff_task = json_at(handoff_task, StatusCode::OK).await;
    let stale_checkpoint = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}/handoff",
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
                "attempt_id": handoff_claim["lease"]["attempt_id"],
                "lease_id": handoff_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": handoff_task["revision"],
            "checkpoint_id": Uuid::new_v4(),
            "reason": "requested"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(stale_checkpoint, StatusCode::CONFLICT).await["error"]["code"],
        "recovery_blocked"
    );
    let bad_recipient = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}/handoff",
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
                "attempt_id": handoff_claim["lease"]["attempt_id"],
                "lease_id": handoff_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": handoff_task["revision"],
            "checkpoint_id": handoff_checkpoint["checkpoint_id"],
            "reason": "requested",
            "recipient_principal_id": Uuid::new_v4()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(bad_recipient, StatusCode::UNPROCESSABLE_ENTITY).await["error"]["code"],
        "invalid_reference"
    );
    let handoff_key = Uuid::new_v4().to_string();
    let handoff_body = json!({
        "ownership": {
            "attempt_id": handoff_claim["lease"]["attempt_id"],
            "lease_id": handoff_claim["lease"]["lease_id"],
            "generation": "1"
        },
        "expected_revision": handoff_task["revision"],
        "checkpoint_id": handoff_checkpoint["checkpoint_id"],
        "reason": "requested",
        "recipient_principal_id": owner_principal
    });
    let handed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}/handoff",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &handoff_key)
        .json(&handoff_body)
        .send()
        .await
        .unwrap();
    let handed = json_at(handed, StatusCode::OK).await;
    assert_eq!(handed["task"]["status"], "worker_lost");
    assert_eq!(handed["recovery"]["cause"], "released");
    assert_eq!(
        handed["recovery"]["checkpoint_id"],
        handoff_checkpoint["checkpoint_id"]
    );
    let replayed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{handoff_id}/handoff",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &handoff_key)
        .json(&handoff_body)
        .send()
        .await
        .unwrap();
    assert_eq!(replayed.headers()["idempotent-replay"], "true");
    let replayed = json_at(replayed, StatusCode::OK).await;
    assert_eq!(
        replayed["recovery"]["recovery_id"],
        handed["recovery"]["recovery_id"]
    );
    let assigned: Uuid = sqlx::query_scalar(
        "SELECT assignee_principal_id FROM aw.task_assignments
         WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&handoff_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(assigned, owner_principal);
    let held_id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "HeldHandoff").await;
    let held_claim = claim(&hub, &cookie, &csrf, &workspace, &held_id).await;
    let held_checkpoint = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_id}/checkpoints",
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
                "attempt_id": held_claim["lease"]["attempt_id"],
                "lease_id": held_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": held_claim["task"]["revision"],
            "completed": ["claimed"],
            "current": "held work",
            "remaining": ["handoff"],
            "dirty_state": "unknown"
        }))
        .send()
        .await
        .unwrap();
    let held_checkpoint = json_at(held_checkpoint, StatusCode::CREATED).await;
    let held_task = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let held_task = json_at(held_task, StatusCode::OK).await;
    let held = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_id}/hold",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": held_task["revision"],
            "reason": "retain for handoff",
            "lease_disposition": "retain"
        }))
        .send()
        .await
        .unwrap();
    let held = json_at(held, StatusCode::OK).await;
    let held_revision = held["revision"].clone();
    let held_named = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_id}/handoff",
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
                "attempt_id": held_claim["lease"]["attempt_id"],
                "lease_id": held_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": held_revision,
            "checkpoint_id": held_checkpoint["checkpoint_id"],
            "reason": "stopping",
            "recipient_principal_id": owner_principal
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(held_named, StatusCode::CONFLICT).await["error"]["code"],
        "scheduling_held"
    );
    let held_release = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_id}/handoff",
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
                "attempt_id": held_claim["lease"]["attempt_id"],
                "lease_id": held_claim["lease"]["lease_id"],
                "generation": "1"
            },
            "expected_revision": held_revision,
            "checkpoint_id": held_checkpoint["checkpoint_id"],
            "reason": "stopping"
        }))
        .send()
        .await
        .unwrap();
    let held_release = json_at(held_release, StatusCode::OK).await;
    assert_eq!(held_release["task"]["status"], "worker_lost");
    assert_eq!(held_release["recovery"]["cause"], "confirmed_stop");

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
    let foreign_checkpoints = checkpoints_uri(&Uuid::new_v4().to_string(), &task_id);
    let foreign = hub
        .client
        .get(foreign_checkpoints)
        .header("X-AW-Version", "1.0")
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(foreign, StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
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

    // Single checkpoint read: tasks.read is required, and a restricted
    // project conceals it until the agent holds its own grant.
    let unscoped = hub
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
            "authority": { "scopes": ["workspace.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    let unscoped = json_at(unscoped, StatusCode::CREATED).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let read_detail = |bearer: &str| hub.client.get(&detail_uri).bearer_auth(bearer);
    let denied = read_detail(&unscoped)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(denied, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
    let workspace_uuid = Uuid::parse_str(&workspace).unwrap();
    let project_uuid = Uuid::parse_str(&project_id).unwrap();
    let visibility: String = sqlx::query_scalar(
        "SELECT visibility FROM aw.projects WHERE workspace_id = $1 AND project_id = $2",
    )
    .bind(workspace_uuid)
    .bind(project_uuid)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(visibility, "restricted");
    let concealed = read_detail(&token)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(concealed, StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    let detail_grant = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.project_grants (workspace_id, grant_id, project_id, principal_id,
         granted_by_principal_id, permission_scope, created_at)
         SELECT $1, $2, $3, $4, owner_principal_id, $5, clock_timestamp()
         FROM aw.principals WHERE workspace_id = $1 AND principal_id = $4",
    )
    .bind(workspace_uuid)
    .bind(detail_grant)
    .bind(project_uuid)
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .bind(json!({"scopes": ["tasks.read"]}))
    .execute(&admin)
    .await
    .unwrap();
    let granted = read_detail(&token)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(granted.status(), StatusCode::OK);
    let granted: Value = serde_json::from_str(&granted.text().await.unwrap()).unwrap();
    assert_eq!(granted, expected[1]);
    sqlx::query("DELETE FROM aw.project_grants WHERE workspace_id = $1 AND grant_id = $2")
        .bind(workspace_uuid)
        .bind(detail_grant)
        .execute(&admin)
        .await
        .unwrap();
    let id = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Transport").await;
    let fixture = Transport {
        admin: &admin,
        tasks: transport_tasks,
        workspace: Uuid::parse_str(&workspace).unwrap(),
        project: Uuid::parse_str(&project_id).unwrap(),
        task: Uuid::parse_str(&id).unwrap(),
        cursor_key,
        token: Proof {
            class: ProofClass::Bearer,
            hex: token,
        },
    };
    // Valid workspace-bound credentials cannot distinguish another workspace
    // from an absent one. An unrecognized credential still returns 401.
    let foreign = || format!("{}/v1/workspaces/{}/inbox", hub.base, Uuid::new_v4());
    let unknown_bearer = random_secret();
    for (bearer, status, code) in [
        (&fixture.token.hex[..], StatusCode::NOT_FOUND, "not_found"),
        (
            unknown_bearer.as_str(),
            StatusCode::UNAUTHORIZED,
            "invalid_credential",
        ),
    ] {
        let denied = hub
            .client
            .get(foreign())
            .header("X-AW-Version", "1.0")
            .bearer_auth(bearer)
            .send()
            .await
            .unwrap();
        assert_eq!(json_at(denied, status).await["error"]["code"], code);
    }
    let proof = cookie.split_once('=').unwrap().1;
    let snapshot = fixture
        .tasks
        .event_snapshot(EventSnapshot {
            proof: browser(proof),
            workspace_id: *fixture.workspace.as_bytes(),
            task_id: *fixture.task.as_bytes(),
            cursor_key,
        })
        .await
        .unwrap();
    let snapshot: Value = serde_json::from_str(&snapshot.body_json).unwrap();
    let cursor = snapshot["resume_cursor"].as_str().unwrap();
    claim(&hub, &cookie, &csrf, &workspace, &id).await;
    fixture.stale_expiry_candidates().await;
    fixture.browser_lock_order(proof).await;
    let agent = Uuid::parse_str(&agent_id).unwrap();
    let owner_principal: Uuid = sqlx::query_scalar(
        "SELECT owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(fixture.workspace)
    .bind(agent)
    .fetch_one(&admin)
    .await
    .unwrap();
    let provision_agent_grant = || async {
        let grant_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.project_grants (workspace_id, grant_id, project_id, principal_id,
             granted_by_principal_id, permission_scope, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp())",
        )
        .bind(fixture.workspace)
        .bind(grant_id)
        .bind(fixture.project)
        .bind(agent)
        .bind(owner_principal)
        .bind(json!({"scopes": ["tasks.read", "tasks.claim"]}))
        .execute(&admin)
        .await
        .unwrap();
        grant_id
    };
    let remove_agent_grant = |grant_id: Uuid| {
        let admin = &admin;
        let workspace = fixture.workspace;
        async move {
            sqlx::query("DELETE FROM aw.project_grants WHERE workspace_id = $1 AND grant_id = $2")
                .bind(workspace)
                .bind(grant_id)
                .execute(admin)
                .await
                .unwrap();
        }
    };
    // D8 A (BLK-18): restricted projects require direct active grants for both
    // the agent and its owner. Provision the agent grant for collection/MCP checks
    // and remove it before inbox tests (which assert missing-grant concealment)
    // and owner_grant_expiry (which manages its own direct grant).
    let collection_grant = provision_agent_grant().await;
    fixture
        .page_scope(Uuid::parse_str(&release_id).unwrap())
        .await;
    fixture.limited_page_authority(credential_id).await;
    remove_agent_grant(collection_grant).await;
    fixture.inbox_scope(proof, agent, credential_id).await;
    fixture
        .inbox_retention(
            &hub,
            &cookie,
            agent,
            credential_id,
            Uuid::parse_str(&release_id).unwrap(),
        )
        .await;
    // Claim before the replay checks log out the browser session. Stop the
    // serving Hub so its worker cannot race the controlled scan below.
    let mut tasks = Vec::new();
    for i in 0..65 {
        let title = format!("Sweep {i}");
        let task = make_task(&hub, &cookie, &csrf, &workspace, &project_id, &title).await;
        claim(&hub, &cookie, &csrf, &workspace, &task).await;
        tasks.push(Uuid::parse_str(&task).unwrap());
    }
    drop(hub);
    tasks.sort_unstable();
    fixture
        .expiry_sweep_retries(&tasks, runtime_url.as_str())
        .await;

    fixture.events(&db, proof, cursor).await;
    let transport_grant = provision_agent_grant().await;
    fixture.finite_responses().await;
    fixture.rejected_receipt_expiry(agent).await;
    remove_agent_grant(transport_grant).await;
    fixture.owner_grant_expiry(agent).await;
    let unavailable_db = PgPool::connect(runtime_url.as_str()).await.unwrap();
    let pending = fixture
        .json_from(&TaskAdapter::new(unavailable_db.clone()))
        .await;
    unavailable_db.close().await;
    rejected(pending).await;
    fixture
        .abandoned_body(&db, credential_id, owner_password)
        .await;
    db.close().await;
}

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
    cursor_key: [u8; 32],
}

impl Transport<'_> {
    async fn expiry_sweep_retries(&self, tasks: &[Uuid], runtime: &str) {
        // Equal deadlines put the 33 original candidates in task ID order.
        let (original, later) = tasks.split_at(33);
        sqlx::query(
            "UPDATE aw.task_leases SET issued_at = now() - interval '2 seconds',
                expires_at = CASE WHEN task_id = ANY($2) THEN now() - interval '1 second'
                                  ELSE now() + interval '2 minutes' END
             WHERE workspace_id = $1 AND task_id = ANY($3) AND ended_at IS NULL",
        )
        .bind(self.workspace)
        .bind(original)
        .bind(tasks)
        .execute(self.admin)
        .await
        .unwrap();

        // Cancel the first tick only once its oldest candidate is waiting.
        let mut scan = LeaseExpiryScan::default();
        let mut clock = self.admin.begin().await.unwrap();
        let blocker = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE",
        )
        .bind(self.workspace)
        .fetch_one(&mut *clock)
        .await
        .unwrap();
        tokio::select! {
            result = self.tasks.expire_due_leases(&mut scan) => panic!("unexpected tick: {result:?}"),
            _ = self.wait_for_reader(blocker, "%workspace_clocks%FOR UPDATE%") => {}
        }
        clock.rollback().await.unwrap();

        // The next full page's first lease hits a real lock timeout. Other
        // candidates can commit, and the error must remain observable.
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(runtime)
            .await
            .unwrap();
        admin_stmt(&pool, "SET lock_timeout = '100ms'").await;
        let scanner = TaskAdapter::new(pool);
        let mut lock = self.admin.begin().await.unwrap();
        sqlx::query(
            "SELECT 1 FROM aw.task_leases WHERE workspace_id = $1 AND task_id = $2 FOR UPDATE",
        )
        .bind(self.workspace)
        .bind(original[1])
        .fetch_one(&mut *lock)
        .await
        .unwrap();
        assert!(matches!(
            timeout(WAIT, scanner.expire_due_leases(&mut scan))
                .await
                .unwrap(),
            Err(TaskFailure::Unavailable)
        ));
        lock.rollback().await.unwrap();
        let pending: Vec<Uuid> = sqlx::query_scalar(
            "SELECT task_id FROM aw.task_leases
             WHERE workspace_id = $1 AND task_id = ANY($2) AND ended_at IS NULL ORDER BY task_id",
        )
        .bind(self.workspace)
        .bind(original)
        .fetch_all(self.admin)
        .await
        .unwrap();
        assert_eq!(pending, original[..2]);

        // A fresh full page becomes due after the sweep began. It must not
        // postpone wrapping to the cancelled and failed candidates.
        sqlx::query(
            "UPDATE aw.task_leases SET expires_at = statement_timestamp()
             WHERE workspace_id = $1 AND task_id = ANY($2) AND ended_at IS NULL",
        )
        .bind(self.workspace)
        .bind(later)
        .execute(self.admin)
        .await
        .unwrap();
        assert_eq!(scanner.expire_due_leases(&mut scan).await.unwrap(), 0);
        assert_eq!(scanner.expire_due_leases(&mut scan).await.unwrap(), 32);
        let retried: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.task_leases
             WHERE workspace_id = $1 AND task_id = ANY($2) AND state = 'expired'",
        )
        .bind(self.workspace)
        .bind(&original[..2])
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(retried, 2);
        assert_eq!(scanner.expire_due_leases(&mut scan).await.unwrap(), 2);
    }

    async fn stale_expiry_candidates(&self) {
        let mut clock = self.admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
            .bind(self.workspace)
            .fetch_one(&mut *clock)
            .await
            .unwrap();
        // Expose an overdue snapshot while the clock holder has a new
        // deadline pending. Neither scanner may act on its provisional read.
        sqlx::query(
            "UPDATE aw.task_leases SET issued_at = now() - interval '2 seconds',
                    expires_at = now() - interval '1 second'
             WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
        )
        .bind(self.workspace)
        .bind(self.task)
        .execute(self.admin)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE aw.task_leases SET expires_at = clock_timestamp() + interval '2 minutes'
             WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
        )
        .bind(self.workspace)
        .bind(self.task)
        .execute(&mut *clock)
        .await
        .unwrap();
        let scans = [self.tasks.clone(), self.tasks.clone()].map(|tasks| {
            tokio::spawn(async move {
                tasks
                    .expire_due_leases(&mut LeaseExpiryScan::default())
                    .await
            })
        });
        timeout(WAIT, async {
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()
                     AND wait_event_type = 'Lock' AND application_name <> 'aw-hub-runtime'
                     AND query LIKE '%FROM aw.workspace_clocks%FOR UPDATE%'",
                )
                .fetch_one(self.admin)
                .await
                .unwrap();
                if waiting >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both scanners must wait for the workspace clock");
        clock.commit().await.unwrap();
        for scan in scans {
            assert_eq!(timeout(WAIT, scan).await.unwrap().unwrap().unwrap(), 0);
        }
        let active: bool = sqlx::query_scalar(
            "SELECT state = 'active' FROM aw.task_leases WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(self.workspace)
        .bind(self.task)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(active);
    }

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

    async fn abandoned_body(&self, db: &PgPool, credential_id: Uuid, password: String) {
        let identity = IdentityAdapter::new(db.clone());
        let session = identity
            .login(Login {
                login_key: "owner@example.test".into(),
                password,
            })
            .await
            .unwrap();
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
        let workspace = *self.workspace.as_bytes();
        let revoke = tokio::spawn(async move {
            identity
                .revoke_credential(
                    browser(&session.proof_hex),
                    workspace,
                    *credential_id.as_bytes(),
                )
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
            cursor_key: self.cursor_key,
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
                cursor_key: self.cursor_key,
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

    async fn inbox_page(
        &self,
        proof: &Proof,
        limit: i64,
        cursor: Option<String>,
    ) -> Result<Body, TaskFailure> {
        let (json, guard) = self
            .tasks
            .list_task_page(ListTaskPage {
                proof: Proof {
                    class: proof.class,
                    hex: proof.hex.clone(),
                },
                workspace_id: *self.workspace.as_bytes(),
                target: TaskCollection::Inbox,
                limit,
                cursor,
                cursor_key: self.cursor_key,
                incarnation: [4; 16],
            })
            .await?;
        let response = disclosure::page_json(guard, json.into());
        assert_eq!(response.headers()["cache-control"], "no-store");
        Ok(response.into_body())
    }

    async fn inbox_scope(&self, browser_proof: &str, other: Uuid, token: Uuid) {
        let owner: Uuid = sqlx::query_scalar(
            "SELECT owner_principal_id FROM aw.principals WHERE workspace_id=$1 AND principal_id=$2"
        ).bind(self.workspace).bind(other).fetch_one(self.admin).await.unwrap();
        let web = browser(browser_proof);
        assert!(matches!(
            self.inbox_page(&self.token, 1, None).await,
            Err(TaskFailure::PermissionDenied)
        ));
        let original: Value = sqlx::query_scalar(
            "SELECT permission_ceiling FROM aw.api_tokens WHERE workspace_id=$1 AND api_token_id=$2"
        ).bind(self.workspace).bind(token).fetch_one(self.admin).await.unwrap();
        let ceiling = |v: Value| {
            sqlx::query(
            "UPDATE aw.api_tokens SET permission_ceiling=$3 WHERE workspace_id=$1 AND api_token_id=$2"
        ).bind(self.workspace).bind(token).bind(v).execute(self.admin)
        };
        ceiling(json!({"scopes":["workspace.read","inbox.read","messages.read","tasks.read"]}))
            .await
            .unwrap();

        let group = Uuid::new_v4();
        let addressed = |id: Uuid| {
            sqlx::query(
            "INSERT INTO aw.messages(workspace_id,message_id,author_principal_id,audience,kind,body,created_at)
             VALUES($1,$2,$3,'addressed','notice','Synthetic test notice',now())"
        ).bind(self.workspace).bind(id).bind(owner).execute(self.admin)
        };
        let group_message = Uuid::new_v4();
        let direct_message = Uuid::new_v4();
        let other_message = Uuid::new_v4();
        for id in [group_message, direct_message, other_message] {
            addressed(id).await.unwrap();
        }
        for (id, who) in [(direct_message, owner), (other_message, other)] {
            sqlx::query("INSERT INTO aw.message_recipients VALUES($1,$2,$3,DEFAULT)")
                .bind(self.workspace)
                .bind(id)
                .bind(who)
                .execute(self.admin)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO aw.workspace_groups(workspace_id,group_id,name) VALUES ($1,$2,'Synthetic readers')")
            .bind(self.workspace).bind(group).execute(self.admin).await.unwrap();
        sqlx::query("INSERT INTO aw.message_recipient_groups(workspace_id,message_id,group_id) VALUES($1,$2,$3)")
            .bind(self.workspace).bind(group_message).bind(group).execute(self.admin).await.unwrap();
        sqlx::query("INSERT INTO aw.message_group_recipient_snapshots VALUES($1,$2,$3,$4)")
            .bind(self.workspace)
            .bind(group_message)
            .bind(group)
            .bind(owner)
            .execute(self.admin)
            .await
            .unwrap();
        for who in [owner, other] {
            sqlx::query("INSERT INTO aw.workspace_group_members VALUES($1,$2,$3,now())")
                .bind(self.workspace)
                .bind(group)
                .bind(who)
                .execute(self.admin)
                .await
                .unwrap();
        }
        let insert = |who: Uuid,
                      id: Uuid,
                      msg: Option<Uuid>,
                      target: Option<Uuid>,
                      event: Option<Uuid>| {
            sqlx::query(
            "INSERT INTO aw.inbox_items(workspace_id,recipient_principal_id,inbox_item_id,kind,message_id,target_type,target_id,event_id,dedup_key,created_at)
             VALUES($1,$2,$3,'notification',$4,CASE WHEN $5::uuid IS NULL THEN NULL ELSE 'task' END,$5,$6,$3::text,now())"
        ).bind(self.workspace).bind(who).bind(id).bind(msg).bind(target).bind(event).execute(self.admin)
        };
        let mut good = Vec::new();
        for (msg, target) in [
            (Some(group_message), None),
            (Some(direct_message), None),
            (None, Some(self.task)),
        ] {
            let id = Uuid::new_v4();
            insert(owner, id, msg, target, None).await.unwrap();
            good.push(id);
        }
        // Recipient alone is not a right to disclose another recipient's source
        // message. Nor may a current group member retroactively join its snapshot.
        insert(owner, Uuid::new_v4(), Some(other_message), None, None)
            .await
            .unwrap();
        insert(other, Uuid::new_v4(), Some(group_message), None, None)
            .await
            .unwrap();
        let other_id = Uuid::new_v4();
        insert(other, other_id, Some(other_message), None, None)
            .await
            .unwrap();
        let event: Uuid=sqlx::query_scalar("SELECT event_id FROM aw.outbox_events WHERE workspace_id=$1 AND event_type='task.changed' AND aggregate_id=$2 LIMIT 1")
            .bind(self.workspace).bind(self.task).fetch_one(self.admin).await.unwrap();
        let event_item = Uuid::new_v4();
        insert(owner, event_item, None, None, Some(event))
            .await
            .unwrap();
        good.push(event_item);
        // The historical UUID is not evidence that the recipient can see an event.
        insert(owner, Uuid::new_v4(), None, None, Some(Uuid::new_v4()))
            .await
            .unwrap();

        async fn decode(mut body: Body) -> Value {
            serde_json::from_slice(&next(&mut body).await.unwrap().unwrap()).unwrap()
        }
        async fn values(
            f: &Transport<'_>,
            proof: &Proof,
            limit: i64,
            cursor: Option<String>,
        ) -> Value {
            decode(f.inbox_page(proof, limit, cursor).await.unwrap()).await
        }
        let ids = |v: &Value| -> Vec<Uuid> {
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| Uuid::parse_str(x["inbox_item_id"].as_str().unwrap()).unwrap())
                .collect()
        };
        let all = values(self, &web, 50, None).await;
        let group_item = good[0];
        let task_item = good[2];
        good.sort();
        assert_eq!(ids(&all), good);
        assert!(
            all["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x["read_status"] == "unread"
                    && x["delivery_status"] == "pending"
                    && x["processing_status"] == "not_required")
        );
        assert_eq!(
            ids(&values(self, &self.token, 50, None).await),
            vec![other_id]
        );
        // Recipient identity plus the owner's restricted project grant is
        // insufficient for an agent. Both current principals must be admitted.
        let agent_task = Uuid::new_v4();
        insert(other, agent_task, None, Some(self.task), None)
            .await
            .unwrap();
        assert!(!ids(&values(self, &self.token, 50, None).await).contains(&agent_task));
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO aw.project_grants(workspace_id,grant_id,project_id,principal_id,granted_by_principal_id,permission_scope,created_at)
                     VALUES($1,$2,$3,$4,$5,$6,now())")
            .bind(self.workspace).bind(grant).bind(self.project).bind(other).bind(owner)
            .bind(json!({"scopes":["tasks.read"]})).execute(self.admin).await.unwrap();
        assert!(ids(&values(self, &self.token, 50, None).await).contains(&agent_task));
        let held = self.inbox_page(&self.token, 50, None).await.unwrap();
        sqlx::query(
            "UPDATE aw.project_grants SET revoked_at=now() WHERE workspace_id=$1 AND grant_id=$2",
        )
        .bind(self.workspace)
        .bind(grant)
        .execute(self.admin)
        .await
        .unwrap();
        rejected(held).await;
        assert!(!ids(&values(self, &self.token, 50, None).await).contains(&agent_task));
        let first = values(self, &web, 2, None).await;
        let cursor = first["next_cursor"].as_str().unwrap().to_owned();
        let second = values(self, &web, 2, Some(cursor.clone())).await;
        assert_eq!([ids(&first), ids(&second)].concat(), good);
        assert!(second["next_cursor"].is_null());
        assert!(matches!(
            self.inbox_page(&self.token, 2, Some(cursor.clone())).await,
            Err(TaskFailure::Cursor)
        ));
        let held = self.inbox_page(&web, 50, None).await.unwrap();
        sqlx::query("DELETE FROM aw.workspace_group_members WHERE workspace_id=$1 AND group_id=$2 AND principal_id=$3")
            .bind(self.workspace).bind(group).bind(owner).execute(self.admin).await.unwrap();
        rejected(held).await;
        assert!(matches!(
            self.inbox_page(&web, 2, Some(cursor)).await,
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));
        assert!(!ids(&values(self, &web, 50, None).await).contains(&group_item));
        // A linked object's access is rechecked even when the recipient has not changed.
        let held = self.inbox_page(&web, 50, None).await.unwrap();
        sqlx::query("UPDATE aw.tasks SET task_scope='{\"restricted\":true}'::jsonb WHERE workspace_id=$1 AND task_id=$2")
            .bind(self.workspace).bind(self.task).execute(self.admin).await.unwrap();
        rejected(held).await;
        let narrowed = ids(&values(self, &web, 50, None).await);
        assert!(!narrowed.contains(&task_item) && !narrowed.contains(&event_item));
        // Linking an already addressed message to that same hidden task must
        // suppress the delivery; the message body/mentions are never disclosed.
        sqlx::query("INSERT INTO aw.message_links VALUES ($1,$2,'task',$3)")
            .bind(self.workspace)
            .bind(direct_message)
            .bind(self.task)
            .execute(self.admin)
            .await
            .unwrap();
        assert!(ids(&values(self, &web, 50, None).await).is_empty());
        sqlx::query(
            "UPDATE aw.tasks SET task_scope='{}'::jsonb WHERE workspace_id=$1 AND task_id=$2",
        )
        .bind(self.workspace)
        .bind(self.task)
        .execute(self.admin)
        .await
        .unwrap();
        ceiling(original).await.unwrap();
    }

    async fn inbox_retention(
        &self,
        hub: &Hub,
        cookie: &str,
        other: Uuid,
        token: Uuid,
        other_task: Uuid,
    ) {
        let web = browser(cookie.split_once('=').unwrap().1);
        let owner: Uuid = sqlx::query_scalar(
            "SELECT owner_principal_id FROM aw.principals WHERE workspace_id=$1 AND principal_id=$2",
        ).bind(self.workspace).bind(other).fetch_one(self.admin).await.unwrap();
        // The first task change precedes the existing replay cursor; the latest
        // one remains present after compaction and tests a mismatched source.
        let (event, through): (Uuid, i64) = sqlx::query_as(
            "SELECT event_id,event_position FROM aw.outbox_events WHERE workspace_id=$1
             AND aggregate_id=$2 AND event_type='task.changed' ORDER BY event_position LIMIT 1",
        )
        .bind(self.workspace)
        .bind(self.task)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let latest: Uuid = sqlx::query_scalar(
            "SELECT event_id FROM aw.outbox_events WHERE workspace_id=$1
             AND aggregate_id=$2 AND event_type='task.changed' ORDER BY event_position DESC LIMIT 1",
        ).bind(self.workspace).bind(self.task).fetch_one(self.admin).await.unwrap();
        assert_ne!(latest, event);

        let insert = |who: Uuid,
                      id: Uuid,
                      target: Option<Uuid>,
                      source: Uuid,
                      status: &'static str| {
            sqlx::query(
            "INSERT INTO aw.inbox_items(workspace_id,recipient_principal_id,inbox_item_id,kind,target_type,
                target_id,event_id,dedup_key,requires_ack,created_at,processed_at,processing_expired_at)
             VALUES($1,$2,$3,'event',CASE WHEN $4::uuid IS NULL THEN NULL ELSE 'task' END,
                $4,$5,$3::text,true,now(),CASE WHEN $6='acknowledged' THEN now() END,
                CASE WHEN $6='expired' THEN now() END)",
        ).bind(self.workspace).bind(who).bind(id).bind(target).bind(source).bind(status).execute(self.admin)
        };
        let scenarios = [
            ("pending", Uuid::new_v4()),
            ("acknowledged", Uuid::new_v4()),
            ("expired", Uuid::new_v4()),
        ];
        for (status, id) in scenarios {
            insert(owner, id, Some(self.task), event, status)
                .await
                .unwrap();
        }
        let only_event = Uuid::new_v4();
        insert(owner, only_event, None, event, "pending")
            .await
            .unwrap();
        let mismatched = Uuid::new_v4();
        insert(owner, mismatched, Some(other_task), latest, "pending")
            .await
            .unwrap();
        let other_recipient = Uuid::new_v4();
        insert(other, other_recipient, Some(self.task), event, "pending")
            .await
            .unwrap();

        fn find(page: &Value, id: Uuid) -> Option<&Value> {
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["inbox_item_id"] == json!(id))
        }
        async fn read_body(mut body: Body) -> Value {
            serde_json::from_slice(&next(&mut body).await.unwrap().unwrap()).unwrap()
        }
        let owner_page = || async {
            let response = hub
                .client
                .get(format!(
                    "{}/v1/workspaces/{}/inbox",
                    hub.base, self.workspace
                ))
                .header("X-AW-Version", "1.0")
                .header("Cookie", cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.headers()["cache-control"], "no-store");
            json_at(response, StatusCode::OK).await
        };
        let stored = || {
            sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(i) FROM aw.inbox_items i WHERE workspace_id=$1 AND event_id=$2 ORDER BY inbox_item_id",
        ).bind(self.workspace).bind(event).fetch_all(self.admin)
        };
        let before = stored().await.unwrap();
        let live = owner_page().await;
        assert!(find(&live, only_event).is_some());
        assert!(find(&live, mismatched).is_none() && find(&live, other_recipient).is_none());
        for (status, id) in scenarios {
            let row = find(&live, id).expect("live obligation");
            assert_eq!(row["event_id"], json!(event));
            assert_eq!(row["processing_status"], status);
        }

        let buffered = self.inbox_page(&web, 50, None).await.unwrap();
        let mut tx = self.admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id=$1 FOR UPDATE")
            .bind(self.workspace)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let trimmed = sqlx::query(
            "DELETE FROM aw.outbox_events WHERE workspace_id=$1 AND event_position<=$2",
        )
        .bind(self.workspace)
        .bind(through)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(trimmed.rows_affected() > 0);
        sqlx::query("UPDATE aw.workspace_clocks SET retained_through=$2 WHERE workspace_id=$1")
            .bind(self.workspace)
            .bind(through)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        rejected(buffered).await;
        let retained = owner_page().await;
        assert!(find(&retained, only_event).is_none());
        assert!(
            find(&retained, mismatched).is_none() && find(&retained, other_recipient).is_none()
        );
        for (status, id) in scenarios {
            let row = find(&retained, id).expect("retained obligation on current canonical task");
            let mut expected = find(&live, id).unwrap().clone();
            expected.as_object_mut().unwrap().remove("event_id");
            assert_eq!(row, &expected);
            assert_eq!(row["processing_status"], status);
            assert_eq!(row["linked_entity"], json!({"kind":"task","id":self.task}));
        }

        let original: Value = sqlx::query_scalar(
            "SELECT permission_ceiling FROM aw.api_tokens WHERE workspace_id=$1 AND api_token_id=$2",
        ).bind(self.workspace).bind(token).fetch_one(self.admin).await.unwrap();
        let ceiling = |v: Value| {
            sqlx::query("UPDATE aw.api_tokens SET permission_ceiling=$3 WHERE workspace_id=$1 AND api_token_id=$2")
            .bind(self.workspace).bind(token).bind(v).execute(self.admin)
        };
        ceiling(json!({"scopes":["inbox.read","events.read","tasks.read"]}))
            .await
            .unwrap();
        let agent_page =
            || async { read_body(self.inbox_page(&self.token, 50, None).await.unwrap()).await };
        // A bearer ceiling is not a project grant. A different recipient's
        // retained obligations cannot appear even after obtaining a grant.
        assert!(find(&agent_page().await, other_recipient).is_none());
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO aw.project_grants(workspace_id,grant_id,project_id,principal_id,granted_by_principal_id,permission_scope,created_at)
                     VALUES($1,$2,$3,$4,$5,$6,now())")
            .bind(self.workspace).bind(grant).bind(self.project).bind(other).bind(owner)
            .bind(json!({"scopes":["tasks.read","events.read"]})).execute(self.admin).await.unwrap();
        let allowed = agent_page().await;
        assert!(
            find(&allowed, other_recipient)
                .expect("authorized recipient")
                .get("event_id")
                .is_none()
        );
        assert!(
            scenarios
                .iter()
                .all(|(_, id)| find(&allowed, *id).is_none())
        );
        let buffered = self.inbox_page(&self.token, 50, None).await.unwrap();
        ceiling(json!({"scopes":["inbox.read","tasks.read"]}))
            .await
            .unwrap();
        rejected(buffered).await;
        assert!(find(&agent_page().await, other_recipient).is_none());
        ceiling(original).await.unwrap();

        let held = self.inbox_page(&web, 50, None).await.unwrap();
        let restrict = |scope: Value| {
            sqlx::query("UPDATE aw.tasks SET task_scope=$3 WHERE workspace_id=$1 AND task_id=$2")
                .bind(self.workspace)
                .bind(self.task)
                .bind(scope)
                .execute(self.admin)
        };
        restrict(json!({"restricted":true})).await.unwrap();
        rejected(held).await;
        let narrowed = owner_page().await;
        assert!(
            scenarios
                .iter()
                .all(|(_, id)| find(&narrowed, *id).is_none())
        );
        assert!(find(&narrowed, mismatched).is_none());
        restrict(json!({})).await.unwrap();
        // The earlier transport tests provision their own agent project grant.
        sqlx::query("DELETE FROM aw.project_grants WHERE workspace_id=$1 AND grant_id=$2")
            .bind(self.workspace)
            .bind(grant)
            .execute(self.admin)
            .await
            .unwrap();
        assert_eq!(
            stored().await.unwrap(),
            before,
            "listing/compaction must not mutate delivery state"
        );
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
                cursor_key: self.cursor_key,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn list_dead_letters_auth_concealment_and_pagination() {
    let _db_guard = DB_SERIALIZE.lock().await;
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

    let migration_role = format!("aw_fixture_migrate_{}", Uuid::new_v4().simple());
    let runtime_role = format!("aw_fixture_runtime_{}", Uuid::new_v4().simple());
    let migration_password = random_secret();
    let runtime_password = random_secret();
    let mut setup = admin.begin().await.expect("begin disposable role setup");
    sqlx::query(
        "SELECT length(set_config('aw.fixture_migration_password', $1, true)),
                length(set_config('aw.fixture_runtime_password', $2, true))",
    )
    .bind(&migration_password)
    .bind(&runtime_password)
    .execute(&mut *setup)
    .await
    .unwrap();
    let roles = format!(
        "DO $fixture$ BEGIN
            EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L VALID UNTIL %L',
                '{migration_role}', current_setting('aw.fixture_migration_password'),
                clock_timestamp() + interval '30 minutes');
            EXECUTE format('CREATE ROLE %I LOGIN PASSWORD %L VALID UNTIL %L',
                '{runtime_role}', current_setting('aw.fixture_runtime_password'),
                clock_timestamp() + interval '30 minutes');
        END $fixture$;
        GRANT CREATE ON DATABASE aw_foundation_test TO {migration_role};
        GRANT CREATE ON SCHEMA public TO {migration_role};",
    );
    sqlx::raw_sql(AssertSqlSafe(roles))
        .execute(&mut *setup)
        .await
        .unwrap();
    setup.commit().await.unwrap();

    let mut migration_url = url.clone();
    migration_url.set_username(&migration_role).unwrap();
    migration_url
        .set_password(Some(&migration_password))
        .unwrap();
    let mut runtime_url = url.clone();
    runtime_url.set_username(&runtime_role).unwrap();
    runtime_url.set_password(Some(&runtime_password)).unwrap();
    migrate(migration_url.as_str());
    let privileges = format!(
        "GRANT USAGE ON SCHEMA aw TO {runtime_role};
         GRANT SELECT ON public._sqlx_migrations TO {runtime_role};
         GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter
            TO {runtime_role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO {runtime_role};",
    );
    sqlx::raw_sql(AssertSqlSafe(privileges))
        .execute(&admin)
        .await
        .unwrap();

    let setup_secret = random_secret();
    let owner_password = random_secret();
    let hub = Hub::launch(runtime_url.as_str(), &setup_secret).await;
    let expires = credential_expiry();

    // Bootstrap primary owner and workspace.
    let created = hub
        .client
        .post(format!("{}/v1/auth/bootstrap", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "setup_secret": setup_secret,
            "email": "dlq-owner@example.test",
            "password": owner_password,
            "display_name": "DLQ Owner",
            "workspace_name": "DLQ Primary"
        }))
        .send()
        .await
        .unwrap();
    let owner_cookie = created.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let bootstrap = json_at(created, StatusCode::CREATED).await;
    let workspace = bootstrap["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace_uuid = Uuid::parse_str(&workspace).unwrap();
    let owner_csrf = bootstrap["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_principal_id: Uuid = sqlx::query_scalar(
        "SELECT principal_id FROM aw.principals WHERE workspace_id = $1 AND kind = 'human' LIMIT 1",
    )
    .bind(workspace_uuid)
    .fetch_one(&admin)
    .await
    .unwrap();

    // Create a second workspace to verify strict cross-workspace isolation.
    let other_ws = hub
        .client
        .post(format!("{}/v1/workspaces", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &owner_cookie)
        .header("X-AW-CSRF", &owner_csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "name": "DLQ Foreign" }))
        .send()
        .await
        .unwrap();
    let foreign_workspace = json_at(other_ws, StatusCode::CREATED).await["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let foreign_workspace_uuid = Uuid::parse_str(&foreign_workspace).unwrap();

    // Invite Admin, Member, and Viewer.
    async fn invite_and_accept(
        hub: &Hub,
        workspace: &str,
        owner_cookie: &str,
        owner_csrf: &str,
        email: &str,
        role: &str,
        name: &str,
    ) -> (String, String, String, Uuid) {
        let password = random_secret();
        let invite = hub
            .client
            .post(format!(
                "{}/v1/workspaces/{workspace}/invitations",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", owner_cookie)
            .header("X-AW-CSRF", owner_csrf)
            .json(&json!({ "email": email, "role": role }))
            .send()
            .await
            .unwrap();
        let invite_secret = json_at(invite, StatusCode::CREATED).await["invite_secret"]
            .as_str()
            .unwrap()
            .to_owned();
        let accepted = hub
            .client
            .post(format!("{}/v1/auth/invitations/accept", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .json(&json!({
                "invite_secret": invite_secret,
                "email": email,
                "password": password,
                "display_name": name
            }))
            .send()
            .await
            .unwrap();
        let cookie = accepted.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = json_at(accepted, StatusCode::OK).await;
        let csrf = body["identity"]["csrf_token"].as_str().unwrap().to_owned();
        let principal_id =
            Uuid::parse_str(body["identity"]["principal_id"].as_str().unwrap()).unwrap();
        (cookie, csrf, password, principal_id)
    }

    let (admin_cookie, admin_csrf, _, _admin_principal) = invite_and_accept(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "dlq-admin@example.test",
        "admin",
        "DLQ Admin",
    )
    .await;
    let (member_cookie, member_csrf, _, member_principal) = invite_and_accept(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "dlq-member@example.test",
        "member",
        "DLQ Member",
    )
    .await;
    let (viewer_cookie, _, _, viewer_principal) = invite_and_accept(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "dlq-viewer@example.test",
        "viewer",
        "DLQ Viewer",
    )
    .await;

    // Issue bearer credentials for Owner, Admin, Member, Agent, and Service.
    async fn issue_bearer(
        hub: &Hub,
        workspace: &str,
        cookie: &str,
        csrf: &str,
        principal_id: Uuid,
        scopes: &[&str],
        expires: &str,
    ) -> String {
        let resp = hub
            .client
            .post(format!(
                "{}/v1/workspaces/{workspace}/credentials",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({
                "principal_id": principal_id,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }))
            .send()
            .await
            .unwrap();
        json_at(resp, StatusCode::CREATED).await["token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    let owner_audit_bearer = issue_bearer(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        owner_principal_id,
        &["audit.read"],
        &expires,
    )
    .await;
    let owner_events_bearer = issue_bearer(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        owner_principal_id,
        &["events.read"],
        &expires,
    )
    .await;
    let admin_principal_id: Uuid = sqlx::query_scalar(
        "SELECT m.principal_id FROM aw.memberships m
         WHERE m.workspace_id = $1 AND m.role = 'admin' LIMIT 1",
    )
    .bind(workspace_uuid)
    .fetch_one(&admin)
    .await
    .unwrap();
    let admin_audit_bearer = issue_bearer(
        &hub,
        &workspace,
        &admin_cookie,
        &admin_csrf,
        admin_principal_id,
        &["audit.read"],
        &expires,
    )
    .await;
    let member_audit_bearer = issue_bearer(
        &hub,
        &workspace,
        &member_cookie,
        &member_csrf,
        member_principal,
        &["audit.read"],
        &expires,
    )
    .await;
    let member_events_bearer = issue_bearer(
        &hub,
        &workspace,
        &member_cookie,
        &member_csrf,
        member_principal,
        &["events.read"],
        &expires,
    )
    .await;

    // Register an agent and a service principal + bearer tokens.
    let agent_resp = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/agents", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &owner_cookie)
        .header("X-AW-CSRF", &owner_csrf)
        .json(&json!({
            "display_name": "DLQ Agent"
        }))
        .send()
        .await
        .unwrap();
    let agent_id = Uuid::parse_str(
        json_at(agent_resp, StatusCode::CREATED).await["agent_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let agent_bearer = issue_bearer(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        agent_id,
        &["events.read"],
        &expires,
    )
    .await;

    let svc_resp = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/service-principals",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &owner_cookie)
        .header("X-AW-CSRF", &owner_csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "name": "dlq-service",
            "authority": { "scopes": ["events.read"] }
        }))
        .send()
        .await
        .unwrap();
    let svc_id = Uuid::parse_str(
        json_at(svc_resp, StatusCode::CREATED).await["principal_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    // Seed an active service bearer token directly (even with audit.read in its ceiling)
    // to verify that services are always denied with 403 permission_denied.
    let svc_secret_bytes = random_key();
    let svc_bearer: String = svc_secret_bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut svc_sha = Sha256::new();
    svc_sha.update(b"aw/bearer/v1\0");
    svc_sha.update(svc_secret_bytes);
    let svc_hash: Vec<u8> = svc_sha.finalize().to_vec();
    sqlx::query(
        "INSERT INTO aw.api_tokens (
            workspace_id, api_token_id, principal_id, issued_by_principal_id, secret_hash,
            permission_ceiling, created_at, expires_at
         ) VALUES (
            $1, $2, $3, $4, $5,
            '{\"scopes\": [\"audit.read\", \"events.read\"]}'::jsonb,
            clock_timestamp(), clock_timestamp() + interval '1 day'
         )",
    )
    .bind(workspace_uuid)
    .bind(Uuid::new_v4())
    .bind(svc_id)
    .bind(owner_principal_id)
    .bind(&svc_hash)
    .execute(&admin)
    .await
    .unwrap();

    // Create projects: workspace-visible A, workspace-visible B, restricted R, archived Z.
    async fn create_project(
        hub: &Hub,
        workspace: &str,
        cookie: &str,
        csrf: &str,
        name: &str,
        visibility: &str,
    ) -> Uuid {
        let resp = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/projects", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({
                "name": name,
                "visibility": visibility,
                "review_policy": {}
            }))
            .send()
            .await
            .unwrap();
        Uuid::parse_str(
            json_at(resp, StatusCode::CREATED).await["project_id"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    }

    let proj_a = create_project(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "Proj A",
        "workspace",
    )
    .await;
    let proj_b = create_project(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "Proj B",
        "workspace",
    )
    .await;
    let proj_r = create_project(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "Proj R",
        "restricted",
    )
    .await;
    let proj_z = create_project(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "Proj Z",
        "workspace",
    )
    .await;

    // Archive proj_z.
    sqlx::query(
        "UPDATE aw.projects SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND project_id = $2",
    )
    .bind(workspace_uuid)
    .bind(proj_z)
    .execute(&admin)
    .await
    .unwrap();

    // Create tasks in proj_a: one visible, one archived, one with non-empty task_scope.
    async fn create_task(
        hub: &Hub,
        workspace: &str,
        cookie: &str,
        csrf: &str,
        project_id: Uuid,
        title: &str,
    ) -> Uuid {
        let resp = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({
                "project_id": project_id,
                "title": title,
                "description": "DLQ test task",
                "priority": 100,
                "acceptance_criteria": ["done"]
            }))
            .send()
            .await
            .unwrap();
        Uuid::parse_str(
            json_at(resp, StatusCode::CREATED).await["task_id"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    }

    let task_a_visible = create_task(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        proj_a,
        "Visible A",
    )
    .await;
    let task_a_archived = create_task(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        proj_a,
        "Archived A",
    )
    .await;
    let task_a_scoped = create_task(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        proj_a,
        "Scoped A",
    )
    .await;
    let task_r = create_task(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        proj_r,
        "Restricted R",
    )
    .await;

    sqlx::query(
        "UPDATE aw.tasks SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(workspace_uuid)
    .bind(task_a_archived)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE aw.tasks SET task_scope = '{\"restricted\": true}'::jsonb
         WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(workspace_uuid)
    .bind(task_a_scoped)
    .execute(&admin)
    .await
    .unwrap();

    // Insert a redacted message and an inbox item pointing to it.
    let redacted_msg_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.messages (
            workspace_id, message_id, project_id, author_principal_id,
            audience, kind, body, created_at, redacted_at
         ) VALUES ($1, $2, $3, $4, 'scope', 'text', 'redacted', clock_timestamp(), clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(redacted_msg_id)
    .bind(proj_a)
    .bind(owner_principal_id)
    .execute(&admin)
    .await
    .unwrap();

    let hidden_inbox_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.inbox_items (
            workspace_id, inbox_item_id, recipient_principal_id, kind,
            message_id, dedup_key, created_at
         ) VALUES ($1, $2, $3, 'message', $4, 'dlq-redacted', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(hidden_inbox_id)
    .bind(owner_principal_id)
    .bind(redacted_msg_id)
    .execute(&admin)
    .await
    .unwrap();

    // Insert a restricted-project external operation (hidden from Admin without grant),
    // plus an archived project_repositories link and an external_operation bound to it,
    // a compacted-event-only inbox_item, and a reply to the redacted message.
    let owner_ops: Vec<Uuid> = sqlx::query_scalar(
        "SELECT operation_id FROM aw.operations
         WHERE workspace_id = $1 AND actor_principal_id = $2
         ORDER BY operation_id LIMIT 2",
    )
    .bind(workspace_uuid)
    .bind(owner_principal_id)
    .fetch_all(&admin)
    .await
    .unwrap();
    let owner_token_id: Uuid = sqlx::query_scalar(
        "SELECT api_token_id FROM aw.api_tokens
         WHERE workspace_id = $1 AND principal_id = $2 LIMIT 1",
    )
    .bind(workspace_uuid)
    .bind(owner_principal_id)
    .fetch_one(&admin)
    .await
    .unwrap();
    let restricted_ext_op_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.external_operations (
            workspace_id, external_operation_id, actor_principal_id, operation_id,
            project_id, api_token_id, destination_kind, action, safe_target, state, created_at, updated_at
         ) VALUES ($1, $2, $3, $4, $5, $6, 'runner', 'launch', '{\"reason\":\"dlq\"}'::jsonb, 'failed', clock_timestamp(), clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(restricted_ext_op_id)
    .bind(owner_principal_id)
    .bind(owner_ops[0])
    .bind(proj_r)
    .bind(owner_token_id)
    .execute(&admin)
    .await
    .unwrap();

    // Active repository with an ARCHIVED project_repositories link (both repo target and
    // external_operation bound to it must be concealed even from Owner).
    let archived_link_repo_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.repositories (workspace_id, repository_id, name, revision)
         VALUES ($1, $2, 'archived-link-repo', 1)",
    )
    .bind(workspace_uuid)
    .bind(archived_link_repo_id)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.project_repositories (workspace_id, project_id, repository_id, revision, archived_at)
         VALUES ($1, $2, $3, 1, clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(proj_a)
    .bind(archived_link_repo_id)
    .execute(&admin)
    .await
    .unwrap();
    let archived_link_ext_op_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.external_operations (
            workspace_id, external_operation_id, actor_principal_id, operation_id,
            project_id, repository_id, api_token_id, destination_kind, action, safe_target, state, created_at, updated_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'git', 'create_branch', '{\"reason\":\"dlq-archived-link\"}'::jsonb, 'failed', clock_timestamp(), clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(archived_link_ext_op_id)
    .bind(owner_principal_id)
    .bind(owner_ops[1])
    .bind(proj_a)
    .bind(archived_link_repo_id)
    .bind(owner_token_id)
    .execute(&admin)
    .await
    .unwrap();

    // Compacted-event-only inbox item (event_id not in outbox_events, no message_id/target_id):
    // must fail closed and be omitted even for Owner.
    let compacted_inbox_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.inbox_items (
            workspace_id, inbox_item_id, recipient_principal_id, kind,
            event_id, dedup_key, created_at
         ) VALUES ($1, $2, $3, 'event', $4, 'dlq-compacted-only', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(compacted_inbox_id)
    .bind(owner_principal_id)
    .bind(Uuid::new_v4())
    .execute(&admin)
    .await
    .unwrap();

    // Reply to the redacted parent message (must be omitted by recursive ancestor concealment).
    let reply_to_redacted_msg_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.messages (
            workspace_id, message_id, project_id, author_principal_id, parent_message_id,
            audience, kind, body, created_at
         ) VALUES ($1, $2, $3, $4, $5, 'scope', 'text', 'reply to redacted', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(reply_to_redacted_msg_id)
    .bind(proj_a)
    .bind(owner_principal_id)
    .bind(redacted_msg_id)
    .execute(&admin)
    .await
    .unwrap();

    // Insert dead letters:
    // 1. dl_ws: workspace-level (project_id IS NULL), t = now - 10s
    // 2. dl_a_tie_low & dl_a_tie_high: both in proj_a with visible task target, EQUAL recorded_at = now - 20s
    //    (tests tie-breaking ORDER BY recorded_at DESC, dead_letter_id ASC)
    // 3. dl_b: proj_b, t = now - 30s
    // 4. dl_r: proj_r (restricted) with task_r, t = now - 5s (visible to Owner, hidden from Admin)
    // 5. Hidden rows that must NEVER be returned:
    //    - dl_archived_proj (proj_z)
    //    - dl_archived_task (task_a_archived)
    //    - dl_scoped_task (task_a_scoped)
    //    - dl_redacted_msg (redacted_msg_id)
    //    - dl_unknown_target (nonexistent task UUID)
    //    - dl_hidden_inbox (inbox_item_id -> redacted message)
    //    - dl_hidden_ext_op (project_id = proj_a, external_operation_id -> proj_r; hidden from Admin/Member)
    //    - dl_foreign_ws (in foreign_workspace_uuid)
    let dl_r = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0001);
    let dl_ws = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0002);
    let dl_a_tie_low = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0003);
    let dl_a_tie_high = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0004);
    let dl_b = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0005);

    struct DlqSeed<'a> {
        ws: Uuid,
        id: Uuid,
        project_id: Option<Uuid>,
        target: Option<(&'a str, Uuid, Option<Uuid>)>,
        inbox_item_id: Option<Uuid>,
        external_operation_id: Option<Uuid>,
        offset_secs: i64,
        reason: &'a str,
    }

    async fn insert_dl(pool: &PgPool, seed: DlqSeed<'_>) {
        let (target_type, target_id, target_project_id) = match seed.target {
            Some((kind, id, proj)) => (Some(kind), Some(id), proj),
            None => (None, None, None),
        };
        sqlx::query(
            "INSERT INTO aw.dead_letters (
                workspace_id, dead_letter_id, revision, event_id, project_id,
                target_type, target_id, target_project_id, inbox_item_id, external_operation_id,
                attempts, safe_reason, status, recorded_at
             ) VALUES (
                $1, $2, 1, $3, $4, $5, $6, $7, $8, $9,
                2, $10, 'dead', TIMESTAMPTZ '2026-12-27T12:00:00Z' - make_interval(secs => $11)
             )",
        )
        .bind(seed.ws)
        .bind(seed.id)
        .bind(Uuid::new_v4())
        .bind(seed.project_id)
        .bind(target_type)
        .bind(target_id)
        .bind(target_project_id)
        .bind(seed.inbox_item_id)
        .bind(seed.external_operation_id)
        .bind(seed.reason)
        .bind(seed.offset_secs as f64)
        .execute(pool)
        .await
        .unwrap();
    }

    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_r,
            project_id: Some(proj_r),
            target: Some(("task", task_r, Some(proj_r))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 5,
            reason: "restricted task",
        },
    )
    .await;
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_ws,
            project_id: None,
            target: None,
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 10,
            reason: "workspace event",
        },
    )
    .await;
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_a_tie_low,
            project_id: Some(proj_a),
            target: Some(("task", task_a_visible, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 20,
            reason: "tie low",
        },
    )
    .await;
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_a_tie_high,
            project_id: Some(proj_a),
            target: Some(("task", task_a_visible, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 20,
            reason: "tie high",
        },
    )
    .await;
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_b,
            project_id: Some(proj_b),
            target: None,
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 30,
            reason: "project b",
        },
    )
    .await;

    // Concealed rows:
    for seed in [
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_z),
            target: None,
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 1,
            reason: "archived project",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("task", task_a_archived, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 2,
            reason: "archived task",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("task", task_a_scoped, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 3,
            reason: "scoped task",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("message", redacted_msg_id, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 4,
            reason: "redacted msg",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("task", Uuid::new_v4(), Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 6,
            reason: "unknown task",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: None,
            inbox_item_id: Some(hidden_inbox_id),
            external_operation_id: None,
            offset_secs: 7,
            reason: "hidden inbox",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("repository", archived_link_repo_id, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 2,
            reason: "archived project_repositories link target",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: None,
            inbox_item_id: None,
            external_operation_id: Some(archived_link_ext_op_id),
            offset_secs: 2,
            reason: "archived project_repositories link ext op",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: None,
            inbox_item_id: Some(compacted_inbox_id),
            external_operation_id: None,
            offset_secs: 3,
            reason: "compacted event only inbox item",
        },
        DlqSeed {
            ws: workspace_uuid,
            id: Uuid::new_v4(),
            project_id: Some(proj_a),
            target: Some(("message", reply_to_redacted_msg_id, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 4,
            reason: "reply to redacted parent message",
        },
        DlqSeed {
            ws: foreign_workspace_uuid,
            id: Uuid::new_v4(),
            project_id: None,
            target: None,
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 1,
            reason: "foreign ws",
        },
    ] {
        insert_dl(&admin, seed).await;
    }
    let dl_restricted_ext = Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0009);
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_restricted_ext,
            project_id: Some(proj_a),
            target: None,
            inbox_item_id: None,
            external_operation_id: Some(restricted_ext_op_id),
            offset_secs: 8,
            reason: "restricted ext op",
        },
    )
    .await;

    let dlq_url = format!("{}/v1/workspaces/{workspace}/events/dead-letters", hub.base);

    // 1. Unauthenticated -> 401, and dual-auth (Authorization + __Host-aw_session) -> 401.
    let unauth = hub
        .client
        .get(&dlq_url)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let dual_auth = hub
        .client
        .get(&dlq_url)
        .header("X-AW-Version", "1.0")
        .header("Cookie", &owner_cookie)
        .bearer_auth(&owner_audit_bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(dual_auth, StatusCode::UNAUTHORIZED).await["error"]["code"],
        "invalid_credential"
    );

    // 2. Auth denials: Member/Viewer without grant, Owner with events.read bearer,
    //    Member with audit.read bearer (cannot widen role), Agent, Service -> 403.
    for resp in [
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &member_cookie)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &viewer_cookie)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&owner_events_bearer)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&member_audit_bearer)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&agent_bearer)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&svc_bearer)
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(
            json_at(resp, StatusCode::FORBIDDEN).await["error"]["code"],
            "permission_denied"
        );
    }

    // Cross-workspace bearer -> 404.
    let foreign_resp = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{foreign_workspace}/events/dead-letters",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .bearer_auth(&owner_audit_bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(foreign_resp, StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );

    // 3. Query parameter validation.
    for bad_query in [
        "?limit=0",
        "?limit=201",
        "?unknown=1",
        "?project_id=invalid",
    ] {
        let resp = hub
            .client
            .get(format!("{dlq_url}{bad_query}"))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            json_at(resp, StatusCode::BAD_REQUEST).await["error"]["code"],
            "invalid_request"
        );
    }

    // 4. Owner WebSession + Bearer: headers, strict schema, ordering, concealment, pagination.
    let resp = hub
        .client
        .get(format!("{dlq_url}?limit=2"))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(Uuid::parse_str(resp.headers()["x-request-id"].to_str().unwrap()).is_ok());
    assert_eq!(resp.headers()["x-aw-version"], "1.0");
    assert_eq!(resp.headers()["cache-control"], "no-store");
    let page1 = json_at(resp, StatusCode::OK).await;
    let items1 = page1["items"].as_array().unwrap();
    assert_eq!(items1.len(), 2);
    assert_eq!(items1[0]["dead_letter_id"], json!(dl_r));
    assert_eq!(items1[1]["dead_letter_id"], json!(dl_restricted_ext));
    let cursor1 = page1["next_cursor"].as_str().unwrap().to_owned();

    // Strict schema check: no internal DB columns, revision is decimal string.
    let allowed_keys = [
        "dead_letter_id",
        "revision",
        "event_id",
        "project_id",
        "target",
        "attempts",
        "safe_reason",
        "recorded_at",
        "status",
    ];
    for item in items1 {
        let obj = item.as_object().unwrap();
        assert!(obj.keys().all(|k| allowed_keys.contains(&k.as_str())));
        assert_eq!(obj["revision"].as_str(), Some("1"));
    }

    // Invalid cursor -> 400 cursor_invalid; changed limit -> 400 cursor_invalid.
    for bad_cursor in ["not-valid-cursor-at-all", &format!("{cursor1}x")] {
        let resp = hub
            .client
            .get(format!("{dlq_url}?limit=2&page_cursor={bad_cursor}"))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            json_at(resp, StatusCode::BAD_REQUEST).await["error"]["code"],
            "cursor_invalid"
        );
    }
    let wrong_limit = hub
        .client
        .get(format!("{dlq_url}?limit=3&page_cursor={cursor1}"))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(wrong_limit, StatusCode::BAD_REQUEST).await["error"]["code"],
        "cursor_invalid"
    );

    // Follow pages to completion: verify exact order (including tie break dl_a_tie_low < dl_a_tie_high).
    let page2 = json_at(
        hub.client
            .get(format!("{dlq_url}?limit=2&page_cursor={cursor1}"))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let items2 = page2["items"].as_array().unwrap();
    assert_eq!(items2.len(), 2);
    assert_eq!(items2[0]["dead_letter_id"], json!(dl_ws));
    assert!(items2[0].get("project_id").is_none());
    assert!(items2[0].get("target").is_none());
    assert_eq!(items2[1]["dead_letter_id"], json!(dl_a_tie_low));
    let cursor2 = page2["next_cursor"].as_str().unwrap().to_owned();

    let page3 = json_at(
        hub.client
            .get(format!("{dlq_url}?limit=2&page_cursor={cursor2}"))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let items3 = page3["items"].as_array().unwrap();
    assert_eq!(items3.len(), 2);
    assert_eq!(items3[0]["dead_letter_id"], json!(dl_a_tie_high));
    assert_eq!(items3[1]["dead_letter_id"], json!(dl_b));
    assert!(page3["next_cursor"].is_null());

    // Owner Bearer with ["audit.read"] sees the exact same 6 rows.
    let owner_bearer_all = json_at(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&owner_audit_bearer)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let owner_bearer_ids: Vec<String> = owner_bearer_all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["dead_letter_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        owner_bearer_ids,
        vec![
            dl_r.to_string(),
            dl_restricted_ext.to_string(),
            dl_ws.to_string(),
            dl_a_tie_low.to_string(),
            dl_a_tie_high.to_string(),
            dl_b.to_string(),
        ]
    );

    // 5. Admin (WebSession + Bearer): omits restricted project rows (dl_r, dl_restricted_ext)
    //    while still seeing workspace-level dl_ws and workspace-visible proj_a / proj_b rows.
    for resp in [
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &admin_cookie)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&admin_audit_bearer)
            .send()
            .await
            .unwrap(),
    ] {
        let body = json_at(resp, StatusCode::OK).await;
        let ids: Vec<String> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["dead_letter_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            ids,
            vec![
                dl_ws.to_string(),
                dl_a_tie_low.to_string(),
                dl_a_tie_high.to_string(),
                dl_b.to_string(),
            ]
        );
    }

    // 6. Designated auditor (Member granted direct action_list_only "audit.read" on proj_a,
    //    and "projects.read" only on proj_b): sees ONLY proj_a rows (never dl_ws, never dl_b).
    let member_audit_grant = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.project_grants (
            workspace_id, grant_id, project_id, principal_id,
            granted_by_principal_id, permission_scope, revision, created_at
         ) VALUES
            ($1, $2, $3, $4, $5, '{\"scopes\": [\"audit.read\"]}'::jsonb, 1, clock_timestamp()),
            ($1, $6, $7, $4, $5, '{\"scopes\": [\"projects.read\"]}'::jsonb, 1, clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(member_audit_grant)
    .bind(proj_a)
    .bind(member_principal)
    .bind(owner_principal_id)
    .bind(Uuid::new_v4())
    .bind(proj_b)
    .execute(&admin)
    .await
    .unwrap();

    for resp in [
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &member_cookie)
            .send()
            .await
            .unwrap(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&member_audit_bearer)
            .send()
            .await
            .unwrap(),
    ] {
        let body = json_at(resp, StatusCode::OK).await;
        let ids: Vec<String> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["dead_letter_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            ids,
            vec![dl_a_tie_low.to_string(), dl_a_tie_high.to_string()]
        );
    }
    // Member bearer with events.read only is still 403 even with project audit.read grant.
    let member_events_denied = hub
        .client
        .get(&dlq_url)
        .header("X-AW-Version", "1.0")
        .bearer_auth(&member_events_bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(member_events_denied, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );

    // Revoke designated auditor's grant -> immediate 403.
    sqlx::query(
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp(), revision = revision + 1
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(workspace_uuid)
    .bind(member_audit_grant)
    .execute(&admin)
    .await
    .unwrap();
    let revoked_resp = hub
        .client
        .get(&dlq_url)
        .header("X-AW-Version", "1.0")
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(revoked_resp, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );

    // Expired audit.read grant for Member -> 403 permission_denied.
    sqlx::query(
        "INSERT INTO aw.project_grants (
            workspace_id, grant_id, project_id, principal_id,
            granted_by_principal_id, permission_scope, revision, created_at, expires_at
         ) VALUES (
            $1, $2, $3, $4, $5, '{\"scopes\": [\"audit.read\"]}'::jsonb, 1,
            clock_timestamp() - interval '10 minutes', clock_timestamp() - interval '1 second'
         )",
    )
    .bind(workspace_uuid)
    .bind(Uuid::new_v4())
    .bind(proj_a)
    .bind(member_principal)
    .bind(owner_principal_id)
    .execute(&admin)
    .await
    .unwrap();
    let expired_grant_resp = hub
        .client
        .get(&dlq_url)
        .header("X-AW-Version", "1.0")
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(expired_grant_resp, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );

    // Viewer designated auditor (granted direct action_list_only "audit.read" on proj_a) ->
    // 200 OK scoped strictly to proj_a (never workspace-level dl_ws or proj_b).
    sqlx::query(
        "INSERT INTO aw.project_grants (
            workspace_id, grant_id, project_id, principal_id,
            granted_by_principal_id, permission_scope, revision, created_at
         ) VALUES (
            $1, $2, $3, $4, $5, '{\"scopes\": [\"audit.read\"]}'::jsonb, 1, clock_timestamp()
         )",
    )
    .bind(workspace_uuid)
    .bind(Uuid::new_v4())
    .bind(proj_a)
    .bind(viewer_principal)
    .bind(owner_principal_id)
    .execute(&admin)
    .await
    .unwrap();
    let viewer_auditor = json_at(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &viewer_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let viewer_ids: Vec<String> = viewer_auditor["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["dead_letter_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        viewer_ids,
        vec![dl_a_tie_low.to_string(), dl_a_tie_high.to_string()]
    );

    // 7. Scope change invalidates existing cursor with 409 scope_changed.
    sqlx::query(
        "UPDATE aw.workspace_clocks SET authz_epoch = authz_epoch + 1 WHERE workspace_id = $1",
    )
    .bind(workspace_uuid)
    .execute(&admin)
    .await
    .unwrap();
    let scope_changed = hub
        .client
        .get(format!("{dlq_url}?limit=2&page_cursor={cursor1}"))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(scope_changed, StatusCode::CONFLICT).await["error"]["code"],
        "scope_changed"
    );

    // 8. Concurrent reads remain consistent.
    let (r1, r2, r3) = tokio::join!(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&owner_audit_bearer)
            .send(),
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &admin_cookie)
            .send(),
    );
    assert_eq!(
        json_at(r1.unwrap(), StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        json_at(r2.unwrap(), StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        json_at(r3.unwrap(), StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // 9. Concealment for subscription targeting restricted project and message mentioning
    //    restricted task: visible to Owner (who has proj_r access), omitted for Admin and
    //    designated Viewer (who lack proj_r access).
    let restricted_sub_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.subscriptions (
            workspace_id, subscription_id, subscriber_principal_id, event_scope, revision, created_at
         ) VALUES ($1, $2, $3, 'selected', 1, clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(restricted_sub_id)
    .bind(owner_principal_id)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.subscription_targets (
            workspace_id, subscription_id, target_type, target_id, project_id
         ) VALUES ($1, $2, 'project', $3, $3)",
    )
    .bind(workspace_uuid)
    .bind(restricted_sub_id)
    .bind(proj_r)
    .execute(&admin)
    .await
    .unwrap();

    let mentions_restricted_msg_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.messages (
            workspace_id, message_id, project_id, author_principal_id,
            audience, kind, body, created_at
         ) VALUES ($1, $2, $3, $4, 'scope', 'text', 'mentions restricted task', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(mentions_restricted_msg_id)
    .bind(proj_a)
    .bind(owner_principal_id)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.message_mentions (workspace_id, message_id, target_type, target_id)
         VALUES ($1, $2, 'task', $3)",
    )
    .bind(workspace_uuid)
    .bind(mentions_restricted_msg_id)
    .bind(task_r)
    .execute(&admin)
    .await
    .unwrap();

    let dl_sub_restricted = Uuid::new_v4();
    let dl_msg_mentions_restricted = Uuid::new_v4();
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_sub_restricted,
            project_id: Some(proj_a),
            target: Some(("subscription", restricted_sub_id, None)),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 1,
            reason: "subscription targeting restricted project",
        },
    )
    .await;
    insert_dl(
        &admin,
        DlqSeed {
            ws: workspace_uuid,
            id: dl_msg_mentions_restricted,
            project_id: Some(proj_a),
            target: Some(("message", mentions_restricted_msg_id, Some(proj_a))),
            inbox_item_id: None,
            external_operation_id: None,
            offset_secs: 1,
            reason: "message mentioning restricted task",
        },
    )
    .await;

    let owner_after = json_at(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let owner_after_ids: Vec<&str> = owner_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["dead_letter_id"].as_str().unwrap())
        .collect();
    assert!(owner_after_ids.contains(&dl_sub_restricted.to_string().as_str()));
    assert!(owner_after_ids.contains(&dl_msg_mentions_restricted.to_string().as_str()));

    for cookie in [&admin_cookie, &viewer_cookie] {
        let body = json_at(
            hub.client
                .get(&dlq_url)
                .header("X-AW-Version", "1.0")
                .header("Cookie", cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let ids: Vec<&str> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["dead_letter_id"].as_str().unwrap())
            .collect();
        assert!(!ids.contains(&dl_sub_restricted.to_string().as_str()));
        assert!(!ids.contains(&dl_msg_mentions_restricted.to_string().as_str()));
    }

    // 10. Live outbox_events aggregate visibility checks (outer WHERE `oe` and
    //     `visible_inbox_items` `e`): even when `dl.target_id IS NULL` and `oe.project_id`
    //     is NULL or visible `proj_a`, hidden aggregates must conceal the dead letter.
    let mut next_event_pos: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(event_position), 0)::bigint FROM aw.outbox_events WHERE workspace_id = $1",
    )
    .bind(workspace_uuid)
    .fetch_one(&admin)
    .await
    .unwrap();

    // Private addressed DM between Member and Viewer (neither Owner nor Admin is a party).
    let private_dm_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.messages (
            workspace_id, message_id, project_id, author_principal_id,
            audience, kind, body, created_at
         ) VALUES ($1, $2, NULL, $3, 'addressed', 'text', 'private member->viewer dm', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(private_dm_id)
    .bind(member_principal)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.message_recipients (workspace_id, message_id, recipient_principal_id)
         VALUES ($1, $2, $3)",
    )
    .bind(workspace_uuid)
    .bind(private_dm_id)
    .bind(viewer_principal)
    .execute(&admin)
    .await
    .unwrap();

    let ev_sub_restricted = Uuid::new_v4();
    let ev_private_dm = Uuid::new_v4();
    let ev_archived_task = Uuid::new_v4();
    for (event_id, event_type, proj, agg_type, agg_id) in [
        (
            ev_sub_restricted,
            "subscription.changed",
            None,
            "subscription",
            restricted_sub_id,
        ),
        (
            ev_private_dm,
            "message.created",
            None,
            "message",
            private_dm_id,
        ),
        (
            ev_archived_task,
            "task.changed",
            Some(proj_a),
            "task",
            task_a_archived,
        ),
    ] {
        next_event_pos += 1;
        sqlx::query(
            "INSERT INTO aw.outbox_events (
                workspace_id, event_position, event_id, event_type, schema_version,
                project_id, aggregate_type, aggregate_id, aggregate_version,
                correlation_id, occurred_at, payload
             ) VALUES (
                $1, $2, $3, $4, 1, $5, $6, $7, 1, $8, clock_timestamp(), '{}'::jsonb
             )",
        )
        .bind(workspace_uuid)
        .bind(next_event_pos)
        .bind(event_id)
        .bind(event_type)
        .bind(proj)
        .bind(agg_type)
        .bind(agg_id)
        .bind(Uuid::new_v4())
        .execute(&admin)
        .await
        .unwrap();
    }

    // Event-only inbox_item pointing to the live outbox event for the archived task in proj_a.
    let live_hidden_event_inbox_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.inbox_items (
            workspace_id, inbox_item_id, recipient_principal_id, kind,
            event_id, dedup_key, created_at
         ) VALUES ($1, $2, $3, 'event', $4, 'dlq-live-hidden-event', clock_timestamp())",
    )
    .bind(workspace_uuid)
    .bind(live_hidden_event_inbox_id)
    .bind(owner_principal_id)
    .bind(ev_archived_task)
    .execute(&admin)
    .await
    .unwrap();

    let dl_oe_sub_restricted = Uuid::new_v4();
    let dl_oe_private_dm = Uuid::new_v4();
    let dl_oe_archived_task = Uuid::new_v4();
    let dl_inbox_live_archived_task = Uuid::new_v4();
    for (dl_id, event_id, project_id, inbox_item_id, reason) in [
        (
            dl_oe_sub_restricted,
            ev_sub_restricted,
            None,
            None,
            "live outbox restricted subscription",
        ),
        (
            dl_oe_private_dm,
            ev_private_dm,
            None,
            None,
            "live outbox private dm",
        ),
        (
            dl_oe_archived_task,
            ev_archived_task,
            Some(proj_a),
            None,
            "live outbox archived task",
        ),
        (
            dl_inbox_live_archived_task,
            Uuid::new_v4(),
            Some(proj_a),
            Some(live_hidden_event_inbox_id),
            "inbox live outbox archived task",
        ),
    ] {
        sqlx::query(
            "INSERT INTO aw.dead_letters (
                workspace_id, dead_letter_id, revision, event_id, project_id,
                inbox_item_id, attempts, safe_reason, status, recorded_at
             ) VALUES (
                $1, $2, 1, $3, $4, $5, 1, $6, 'dead', TIMESTAMPTZ '2026-12-27T12:00:00Z'
             )",
        )
        .bind(workspace_uuid)
        .bind(dl_id)
        .bind(event_id)
        .bind(project_id)
        .bind(inbox_item_id)
        .bind(reason)
        .execute(&admin)
        .await
        .unwrap();
    }

    let owner_oe = json_at(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let owner_oe_ids: Vec<&str> = owner_oe["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["dead_letter_id"].as_str().unwrap())
        .collect();
    assert!(owner_oe_ids.contains(&dl_oe_sub_restricted.to_string().as_str()));
    assert!(!owner_oe_ids.contains(&dl_oe_private_dm.to_string().as_str()));
    assert!(!owner_oe_ids.contains(&dl_oe_archived_task.to_string().as_str()));
    assert!(!owner_oe_ids.contains(&dl_inbox_live_archived_task.to_string().as_str()));

    let admin_oe = json_at(
        hub.client
            .get(&dlq_url)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &admin_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let admin_oe_ids: Vec<&str> = admin_oe["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["dead_letter_id"].as_str().unwrap())
        .collect();
    assert!(!admin_oe_ids.contains(&dl_oe_sub_restricted.to_string().as_str()));
    assert!(!admin_oe_ids.contains(&dl_oe_private_dm.to_string().as_str()));
    assert!(!admin_oe_ids.contains(&dl_oe_archived_task.to_string().as_str()));
    assert!(!admin_oe_ids.contains(&dl_inbox_live_archived_task.to_string().as_str()));
}
