#[cfg(all(feature = "mcp-http-test", debug_assertions))]
#[path = "support/mcp_http.rs"]
mod mcp_http;

use std::{
    env,
    io::{BufRead, BufReader},
    path::PathBuf,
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

fn aw_bin() -> PathBuf {
    let mut path = env::current_exe().unwrap();
    path.pop();
    path.pop();
    path.push("aw");
    path
}

fn aw(base: &str, bearer: &str, args: &[&str]) -> (i32, Value) {
    let output = Command::new(aw_bin())
        .args(args)
        .arg("--json")
        .arg("--base")
        .arg(base)
        .env("AW_HUB_BEARER", bearer)
        .env_remove("AW_HUB_DATABASE_URL")
        .output()
        .expect("run aw");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains(bearer) && !stderr.contains(bearer),
        "the CLI printed the bearer"
    );
    let body = if output.status.success() {
        serde_json::from_str(stdout.trim()).unwrap_or_else(|_| json!({ "raw": stdout.to_string() }))
    } else {
        serde_json::from_str(stderr.trim()).unwrap_or_else(|_| json!({ "raw": stderr.to_string() }))
    };
    (output.status.code().unwrap_or(6), body)
}

async fn json_at(response: reqwest::Response, status: StatusCode) -> Value {
    let actual = response.status();
    let replay = response
        .headers()
        .get("idempotent-replay")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(actual, status, "{body}");
    let mut value: Value = serde_json::from_str(&body).unwrap();
    value["_replay"] = json!(replay);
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
async fn task_claim_fence_receipt_and_two_clients() {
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
    let owner = bootstrap["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let other = hub
        .client
        .post(format!("{}/v1/workspaces", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "name": "Other" }))
        .send()
        .await
        .unwrap();
    let other_workspace = json_at(other, StatusCode::CREATED).await["workspace_id"]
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
        .json(&json!({ "name": "Smoke", "review_policy": {} }))
        .send()
        .await
        .unwrap();
    let project_id = json_at(project, StatusCode::CREATED).await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/agents", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "display_name": "Runner" }))
        .send()
        .await
        .unwrap();
    let agent_id = json_at(agent, StatusCode::CREATED).await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // D8 A (BLK-18): a restricted project requires direct active grants for both
    // the agent and its owner. Provision the agent grant for the baseline flow.
    let grant_url = format!(
        "{}/v1/workspaces/{workspace}/projects/{project_id}/grants",
        hub.base
    );
    let grant_post = |path: &str| {
        hub.client
            .post(path)
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
    };
    let initial_grant = json_at(
        grant_post(&grant_url)
            .json(&json!({
                "principal_id": agent_id,
                "authority": { "scopes": [
                    "tasks.read", "tasks.update", "tasks.claim", "tasks.result", "operations.read"
                ] },
                "reason": "Authorize the agent on the restricted baseline project"
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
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
            "authority": { "scopes": [
                "workspace.read", "agents.session", "tasks.read", "tasks.update",
                "tasks.claim", "tasks.result", "operations.read"
            ] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    let issued = json_at(issued, StatusCode::CREATED).await;
    #[cfg(all(feature = "mcp-http-test", debug_assertions))]
    let credential_id = issued["credential"]["credential_id"].as_str().unwrap();
    let token = issued["token"].as_str().unwrap().to_owned();
    let opened = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/agents/{agent_id}/sessions",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "negotiation": {
                "client_kind": "cli",
                "client_version": "0.1.0",
                "versions": ["1.0"],
                "capabilities": ["tasks.claim"]
            }
        }))
        .send()
        .await
        .unwrap();
    let session_id = json_at(opened, StatusCode::CREATED).await["session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let create_key = Uuid::new_v4().to_string();
    let task_body = json!({
        "project_id": project_id,
        "title": "Baseline",
        "description": "No dependencies and no locks.",
        "priority": 0,
        "acceptance_criteria": ["recorded result"]
    });
    let created_task = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &create_key)
        .json(&task_body)
        .send()
        .await
        .unwrap();
    let task = json_at(created_task, StatusCode::CREATED).await;
    assert_eq!(task["_replay"], "");
    let task_id = task["task_id"].as_str().unwrap().to_owned();
    let replay = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", &create_key)
        .json(&task_body)
        .send()
        .await
        .unwrap();
    let replayed = json_at(replay, StatusCode::CREATED).await;
    assert_eq!(replayed["_replay"], "true");
    assert_eq!(replayed["task_id"], task_id);

    let hidden = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{other_workspace}/tasks/{task_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    let hidden = json_at(hidden, StatusCode::NOT_FOUND).await;
    assert_eq!(hidden["error"]["code"], "not_found");

    let context = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/context",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    let context = json_at(context, StatusCode::OK).await;
    assert_eq!(context["complete"], true);
    assert!(!context["items"].as_array().unwrap().is_empty());

    let claim_one = Uuid::new_v4().to_string();
    let claim_two = Uuid::new_v4().to_string();
    let claim_json = json!({ "expected_revision": "1", "session_id": session_id });
    let send_claim = |key: String| {
        hub.client
            .post(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}/claim",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key)
            .json(&claim_json)
            .send()
    };
    let (left, right) = tokio::join!(send_claim(claim_one.clone()), send_claim(claim_two));
    let mut outcomes = Vec::new();
    for response in [left.unwrap(), right.unwrap()] {
        let status = response.status();
        let replay = response
            .headers()
            .get("idempotent-replay")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = response.text().await.unwrap();
        let mut value: Value = serde_json::from_str(&body).unwrap();
        value["_status"] = json!(status.as_u16());
        value["_replay"] = json!(replay);
        outcomes.push(value);
    }
    let won = outcomes
        .iter()
        .find(|item| item["_status"] == 200)
        .expect("one claim commits")
        .clone();
    let lost = outcomes
        .iter()
        .find(|item| item["_status"] == 409)
        .expect("the other claim conflicts");
    assert_eq!(lost["error"]["code"], "claim_conflict");
    let lease_id = won["lease"]["lease_id"].as_str().unwrap().to_owned();
    let attempt_id = won["lease"]["attempt_id"].as_str().unwrap().to_owned();
    assert_eq!(won["lease"]["generation"], "1");
    assert_eq!(won["lease"]["owner"]["principal_id"], agent_id);
    assert_eq!(won["lease"]["session_id"], session_id);
    let replay_claim = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("Idempotency-Key", &claim_one)
        .json(&claim_json)
        .send()
        .await
        .unwrap();
    let replay_status = replay_claim.status();
    let replay_header = replay_claim
        .headers()
        .get("idempotent-replay")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let replay_body: Value = replay_claim.json().await.unwrap();
    if replay_status == StatusCode::OK {
        assert_eq!(replay_header, "true");
        assert_eq!(replay_body["lease"]["lease_id"], lease_id);
    } else {
        assert_eq!(replay_status, StatusCode::CONFLICT);
        assert_eq!(replay_body["error"]["code"], "claim_conflict");
        assert_eq!(replay_header, "true");
    }
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.task_attempts WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&task_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(attempts, 1);

    let stale = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/start",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "2",
            "context_version": context["context_version"],
            "ownership": {
                "attempt_id": attempt_id,
                "lease_id": lease_id,
                "generation": "9"
            }
        }))
        .send()
        .await
        .unwrap();
    let stale = json_at(stale, StatusCode::CONFLICT).await;
    assert_eq!(stale["error"]["code"], "stale_fence");

    let fresh_context = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/context",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    let fresh_context = json_at(fresh_context, StatusCode::OK).await;
    let revision_conflict = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/start",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "context_version": fresh_context["context_version"],
            "ownership": {
                "attempt_id": attempt_id,
                "lease_id": lease_id,
                "generation": "1"
            }
        }))
        .send()
        .await
        .unwrap();
    let revision_conflict = json_at(revision_conflict, StatusCode::CONFLICT).await;
    assert_eq!(revision_conflict["error"]["code"], "revision_conflict");

    let second_task = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "project_id": project_id,
            "title": "Client",
            "description": "CLI follows the same task path.",
            "priority": 1,
            "acceptance_criteria": ["cli result"]
        }))
        .send()
        .await
        .unwrap();
    let second_id = json_at(second_task, StatusCode::CREATED).await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (code, cli_context) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "context",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
        ],
    );
    assert_eq!(code, 0, "{cli_context}");
    let (code, claimed) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "claim",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
            "--revision",
            "1",
            "--session",
            &session_id,
            "--idempotency-key",
            &Uuid::new_v4().to_string(),
        ],
    );
    assert_eq!(code, 0, "{claimed}");
    let (code, cli_context) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "context",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
        ],
    );
    assert_eq!(code, 0);
    let (code, started) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "start",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
            "--revision",
            claimed["task"]["revision"].as_str().unwrap(),
            "--attempt",
            claimed["lease"]["attempt_id"].as_str().unwrap(),
            "--lease",
            claimed["lease"]["lease_id"].as_str().unwrap(),
            "--generation",
            "1",
            "--context-version",
            cli_context["context_version"].as_str().unwrap(),
            "--idempotency-key",
            &Uuid::new_v4().to_string(),
        ],
    );
    assert_eq!(code, 0, "{started}");
    assert_eq!(started["status"], "working");
    let (code, cli_context) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "context",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
        ],
    );
    assert_eq!(code, 0, "{cli_context}");
    let (code, published) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "result",
            "--workspace",
            &workspace,
            "--task",
            &second_id,
            "--revision",
            started["revision"].as_str().unwrap(),
            "--attempt",
            claimed["lease"]["attempt_id"].as_str().unwrap(),
            "--lease",
            claimed["lease"]["lease_id"].as_str().unwrap(),
            "--generation",
            "1",
            "--context-version",
            cli_context["context_version"].as_str().unwrap(),
            "--summary",
            "cli recorded the result",
            "--idempotency-key",
            &Uuid::new_v4().to_string(),
        ],
    );
    assert_eq!(code, 0, "{published}");
    let result_id = published["result_id"].as_str().unwrap();
    let read_back = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{second_id}/results/{result_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let read_back = json_at(read_back, StatusCode::OK).await;
    assert_eq!(read_back["summary"], "cli recorded the result");

    let third = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "project_id": project_id,
            "title": "Expiry",
            "description": "An expired fence cannot publish.",
            "priority": 0,
            "acceptance_criteria": ["rejected write"]
        }))
        .send()
        .await
        .unwrap();
    let third_id = json_at(third, StatusCode::CREATED).await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Add immutable history to the real published result, including a timestamp tie.
    let tied_result = Uuid::from_u128(1);
    let older_result = Uuid::from_u128(2);
    let inserted = sqlx::query(
        "INSERT INTO aw.task_results (workspace_id, result_id, task_id, attempt_id, version,
                                      published_by_principal_id, summary, published_at)
         SELECT workspace_id, $3::uuid, task_id, attempt_id, 2,
                published_by_principal_id, 'same publication time', published_at
           FROM aw.task_results WHERE workspace_id = $1 AND result_id = $2
         UNION ALL
         SELECT workspace_id, $4::uuid, task_id, attempt_id, 3,
                published_by_principal_id, 'older publication time', published_at - INTERVAL '1 second'
           FROM aw.task_results WHERE workspace_id = $1 AND result_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(result_id).unwrap())
    .bind(tied_result)
    .bind(older_result)
    .execute(&admin)
    .await
    .unwrap();
    assert_eq!(inserted.rows_affected(), 2);

    // Temporarily revoke the agent's grant before minting the browser cursor so
    // the results collection test exercises missing-grant concealment and grant/revoke transitions.
    let initial_grant_id = initial_grant["project_grant_id"].as_str().unwrap();
    assert_eq!(
        json_at(
            grant_post(&format!("{grant_url}/{initial_grant_id}/revoke"))
                .json(&json!({
                    "expected_revision": initial_grant["revision"],
                    "reason": "Exercise missing-grant concealment on results collection"
                }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await["status"],
        "revoked"
    );

    let results_url = format!(
        "{}/v1/workspaces/{workspace}/tasks/{second_id}/results",
        hub.base
    );
    let browser_get = |path: &str| {
        hub.client
            .get(path)
            .header("X-AW-Version", "1.0")
            .header("Cookie", &cookie)
    };
    let first_response = browser_get(&format!("{results_url}?limit=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(first_response.status(), StatusCode::OK);
    assert_eq!(first_response.headers()["cache-control"], "no-store");
    assert_eq!(first_response.headers()["x-aw-version"], "1.0");
    assert!(first_response.headers().contains_key("x-request-id"));
    let first: Value = first_response.json().await.unwrap();
    assert_eq!(
        first["items"],
        json!([{
            "result_id": tied_result,
            "task_id": second_id,
            "attempt_id": read_back["attempt_id"],
            "revision": "2",
            "summary": "same publication time",
            "author": null,
            "created_at": read_back["created_at"],
        }])
    );
    let cursor = first["next_cursor"].as_str().unwrap();
    let second_page = browser_get(&format!("{results_url}?limit=1&page_cursor={cursor}"))
        .send()
        .await
        .unwrap();
    let second_page = json_at(second_page, StatusCode::OK).await;
    let mut expected = read_back.clone();
    expected.as_object_mut().unwrap().remove("_replay");
    expected["author"] = Value::Null;
    assert_eq!(second_page["items"], json!([expected]));
    let next = second_page["next_cursor"].as_str().unwrap();
    let final_page = browser_get(&format!("{results_url}?limit=1&page_cursor={next}"))
        .send()
        .await
        .unwrap();
    let final_page = json_at(final_page, StatusCode::OK).await;
    assert_eq!(final_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(final_page["items"][0]["result_id"], json!(older_result));
    assert_eq!(final_page["next_cursor"], Value::Null);

    let empty_url = format!(
        "{}/v1/workspaces/{workspace}/tasks/{third_id}/results",
        hub.base
    );
    let empty = json_at(
        browser_get(&empty_url).send().await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["next_cursor"], Value::Null);
    for path in [
        format!("{empty_url}?limit=1&page_cursor={cursor}"),
        format!("{results_url}?limit=1&page_cursor={cursor}x"),
    ] {
        let error = json_at(
            browser_get(&path).send().await.unwrap(),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(error["error"]["code"], "cursor_invalid");
    }
    let bearer_get = |path: &str| {
        hub.client
            .get(path)
            .header("X-AW-Version", "1.0")
            .bearer_auth(&token)
    };
    let first_page_url = format!("{results_url}?limit=1");
    let hidden = json_at(
        bearer_get(&first_page_url).send().await.unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(hidden["error"]["code"], "not_found");

    let grant = grant_post(&grant_url)
        .json(&json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["tasks.read"] },
            "reason": "Authorize the results collection fixture"
        }))
        .send()
        .await
        .unwrap();
    let grant = json_at(grant, StatusCode::CREATED).await;
    let stale = json_at(
        browser_get(&format!("{first_page_url}&page_cursor={cursor}"))
            .send()
            .await
            .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale["error"]["code"], "scope_changed");

    let fresh = json_at(
        browser_get(&first_page_url).send().await.unwrap(),
        StatusCode::OK,
    )
    .await;
    let fresh_cursor = fresh["next_cursor"].as_str().unwrap();
    let bearer = json_at(
        bearer_get(&first_page_url).send().await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(bearer["items"], first["items"]);
    let error = json_at(
        bearer_get(&format!("{first_page_url}&page_cursor={fresh_cursor}"))
            .send()
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(error["error"]["code"], "cursor_invalid");
    let foreign_url = format!(
        "{}/v1/workspaces/{other_workspace}/tasks/{second_id}/results",
        hub.base
    );
    assert_eq!(
        bearer_get(&foreign_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let grant_id = grant["project_grant_id"].as_str().unwrap();
    let revoked = grant_post(&format!("{grant_url}/{grant_id}/revoke"))
        .json(&json!({
            "expected_revision": grant["revision"],
            "reason": "Restore the original fixture authority"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_at(revoked, StatusCode::OK).await["status"], "revoked");
    let bearer_cursor = bearer["next_cursor"].as_str().unwrap();
    let hidden = json_at(
        bearer_get(&format!("{first_page_url}&page_cursor={bearer_cursor}"))
            .send()
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(hidden["error"]["code"], "not_found");

    // Re-provision the agent's direct project grant for the subsequent CLI and MCP checks.
    json_at(
        grant_post(&grant_url)
            .json(&json!({
                "principal_id": agent_id,
                "authority": { "scopes": [
                    "tasks.read", "tasks.update", "tasks.claim", "tasks.result", "operations.read"
                ] },
                "reason": "Restore agent grant on restricted baseline project"
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;

    let (code, expired_claim) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "claim",
            "--workspace",
            &workspace,
            "--task",
            &third_id,
            "--revision",
            "1",
            "--session",
            &session_id,
            "--idempotency-key",
            &Uuid::new_v4().to_string(),
        ],
    );
    assert_eq!(code, 0, "{expired_claim}");
    let (code, expired_context) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "context",
            "--workspace",
            &workspace,
            "--task",
            &third_id,
        ],
    );
    assert_eq!(code, 0);
    let (code, expired_start) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "start",
            "--workspace",
            &workspace,
            "--task",
            &third_id,
            "--revision",
            expired_claim["task"]["revision"].as_str().unwrap(),
            "--attempt",
            expired_claim["lease"]["attempt_id"].as_str().unwrap(),
            "--lease",
            expired_claim["lease"]["lease_id"].as_str().unwrap(),
            "--generation",
            "1",
            "--context-version",
            expired_context["context_version"].as_str().unwrap(),
            "--idempotency-key",
            &Uuid::new_v4().to_string(),
        ],
    );
    assert_eq!(code, 0, "{expired_start}");
    sqlx::query(
        "UPDATE aw.task_leases AS lease
         SET issued_at = clock.stamp - interval '2 seconds',
             expires_at = clock.stamp - interval '1 second'
         FROM (SELECT clock_timestamp() AS stamp) AS clock
         WHERE lease.workspace_id = $1 AND lease.lease_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(expired_claim["lease"]["lease_id"].as_str().unwrap()).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let (code, expired_context) = aw(
        &hub.base,
        &token,
        &[
            "tasks",
            "context",
            "--workspace",
            &workspace,
            "--task",
            &third_id,
        ],
    );
    assert_eq!(code, 0);
    let rejected = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{third_id}/results",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": expired_start["revision"],
            "summary": "too late",
            "context_version": expired_context["context_version"],
            "ownership": {
                "attempt_id": expired_claim["lease"]["attempt_id"],
                "lease_id": expired_claim["lease"]["lease_id"],
                "generation": "1"
            }
        }))
        .send()
        .await
        .unwrap();
    let rejected = json_at(rejected, StatusCode::CONFLICT).await;
    assert_eq!(rejected["error"]["code"], "stale_fence");
    let lease_state: String = sqlx::query_scalar(
        "SELECT state FROM aw.task_leases WHERE workspace_id = $1 AND lease_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(expired_claim["lease"]["lease_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(lease_state, "expired");
    let task_state: String =
        sqlx::query_scalar("SELECT state FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2")
            .bind(Uuid::parse_str(&workspace).unwrap())
            .bind(Uuid::parse_str(&third_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(task_state, "worker_lost");
    let results: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.task_results WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&third_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(results, 0);
    let leaked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM aw.outbox_events WHERE payload::text LIKE '%Baseline%')",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(!leaked);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.audit_records WHERE action = 'tasks.claim' AND result = 'succeeded'",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(audited >= 1);
    let _ = owner;
    #[cfg(not(all(feature = "mcp-http-test", debug_assertions)))]
    {
        // The same authenticated fixture never sees this route in an ordinary Hub.
        let response = hub
            .client
            .post(format!("{}/mcp", hub.base))
            .header("Host", "hub.example.test")
            .header("Accept", "application/json, text/event-stream")
            .header("X-AW-Version", "1.0")
            .header("MCP-Protocol-Version", "2025-11-25")
            .bearer_auth(&token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get("mcp-session-id").is_none());
    }
    #[cfg(all(feature = "mcp-http-test", debug_assertions))]
    mcp_http::exercise(mcp_http::Fixture {
        hub: &hub,
        admin: &admin,
        token: &token,
        credential_id,
        session: &session_id,
        workspace: &workspace,
        other_workspace: &other_workspace,
        project: &project_id,
        agent: &agent_id,
        cookie: &cookie,
        csrf: &csrf,
    })
    .await;
}
