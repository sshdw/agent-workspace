use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, Once},
    time::Duration,
};

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::sync::Barrier;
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
    let body = response.text().await.unwrap_or_default();
    assert_eq!(actual, status, "{body}");
    serde_json::from_str(&body).unwrap()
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
async fn coordination_graph_readiness_and_advisory_locks() {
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

    async fn project(hub: &Hub, cookie: &str, csrf: &str, workspace: &str, name: &str) -> String {
        let response = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/projects", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({ "name": name, "review_policy": {} }))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::CREATED).await["project_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let project_id = project(&hub, &cookie, &csrf, &workspace, "Coord").await;
    let other_project = project(&hub, &cookie, &csrf, &workspace, "Hidden").await;
    let foreign_project = project(&hub, &cookie, &csrf, &other_workspace, "Foreign").await;

    async fn agent(
        hub: &Hub,
        cookie: &str,
        csrf: &str,
        workspace: &str,
        name: &str,
        expires: &str,
    ) -> (String, String, String) {
        let created = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/agents", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({ "display_name": name }))
            .send()
            .await
            .unwrap();
        let agent_id = json_at(created, StatusCode::CREATED).await["agent_id"]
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
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({
                "principal_id": agent_id,
                "authority": { "scopes": [
                    "workspace.read", "agents.session", "tasks.read", "tasks.claim",
                    "resources.declare", "resources.read"
                ] },
                "expires_at": expires
            }))
            .send()
            .await
            .unwrap();
        let token = json_at(issued, StatusCode::CREATED).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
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
        (agent_id, token, session_id)
    }
    let (_agent_a, token_a, session_a) =
        agent(&hub, &cookie, &csrf, &workspace, "Alpha", &expires).await;
    let (_agent_b, token_b, session_b) =
        agent(&hub, &cookie, &csrf, &workspace, "Beta", &expires).await;
    // D8 A (BLK-18): restricted projects require direct active grants for both
    // the agent and its owner. Grant Alpha and Beta access to Coord (not Hidden).
    for agent_id in [&_agent_a, &_agent_b] {
        let granted = hub
            .client
            .post(format!(
                "{}/v1/workspaces/{workspace}/projects/{project_id}/grants",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({
                "principal_id": agent_id,
                "authority": { "scopes": [
                    "tasks.read", "tasks.claim", "resources.declare", "resources.read"
                ] },
                "reason": "Authorize coordination fixture agent on restricted Coord project"
            }))
            .send()
            .await
            .unwrap();
        json_at(granted, StatusCode::CREATED).await;
    }

    async fn task(
        hub: &Hub,
        cookie: &str,
        csrf: &str,
        workspace: &str,
        project: &str,
        title: &str,
        priority: i64,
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
                "description": "Coordination fixture.",
                "priority": priority,
                "acceptance_criteria": ["graph holds"]
            }))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::CREATED).await["task_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let left = task(&hub, &cookie, &csrf, &workspace, &project_id, "Left", 10).await;
    let right = task(&hub, &cookie, &csrf, &workspace, &project_id, "Right", 1).await;
    let held_task = task(&hub, &cookie, &csrf, &workspace, &project_id, "Held", 5).await;
    let cross_project = task(&hub, &cookie, &csrf, &workspace, &other_project, "Cross", 0).await;
    let foreign = task(
        &hub,
        &cookie,
        &csrf,
        &other_workspace,
        &foreign_project,
        "Foreign",
        0,
    )
    .await;
    let claim_left = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Claim left",
        3,
    )
    .await;
    let claim_right = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Claim right",
        3,
    )
    .await;

    let cycle = hub
        .client
        .put(format!(
            "{}/v1/workspaces/{workspace}/tasks/{left}/dependencies",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "1", "predecessor_task_ids": [left] }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(cycle, StatusCode::CONFLICT).await["error"]["code"],
        "dependency_cycle"
    );
    let foreign_edge = hub
        .client
        .put(format!(
            "{}/v1/workspaces/{workspace}/tasks/{left}/dependencies",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "1", "predecessor_task_ids": [foreign] }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(foreign_edge, StatusCode::UNPROCESSABLE_ENTITY).await["error"]["code"],
        "invalid_reference"
    );
    let project_edge = hub
        .client
        .put(format!(
            "{}/v1/workspaces/{workspace}/tasks/{left}/dependencies",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "1", "predecessor_task_ids": [cross_project] }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(project_edge, StatusCode::UNPROCESSABLE_ENTITY).await["error"]["code"],
        "invalid_reference"
    );

    let barrier = Arc::new(Barrier::new(2));
    let send_edge = |task_id: String, predecessor: String, gate: Arc<Barrier>| {
        let cookie = cookie.clone();
        let csrf = csrf.clone();
        let workspace = workspace.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        async move {
            gate.wait().await;
            client
                .put(format!(
                    "{base}/v1/workspaces/{workspace}/tasks/{task_id}/dependencies"
                ))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/json")
                .header("Origin", ORIGIN)
                .header("Cookie", cookie)
                .header("X-AW-CSRF", csrf)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({ "expected_revision": "1", "predecessor_task_ids": [predecessor] }))
                .send()
                .await
                .unwrap()
        }
    };
    let (first, second) = tokio::join!(
        send_edge(left.clone(), right.clone(), Arc::clone(&barrier)),
        send_edge(right.clone(), left.clone(), barrier)
    );
    let mut edge_codes = Vec::new();
    for response in [first, second] {
        let status = response.status();
        let body = response.text().await.unwrap();
        let value: Value = serde_json::from_str(&body).unwrap_or(json!({}));
        edge_codes.push(if status == StatusCode::OK {
            "ok".to_owned()
        } else {
            value["error"]["code"].as_str().unwrap_or("").to_owned()
        });
    }
    edge_codes.sort();
    assert_eq!(edge_codes, ["dependency_cycle", "ok"]);
    let mut dependent = None;
    for task_id in [&left, &right] {
        let response = hub
            .client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        let body = json_at(response, StatusCode::OK).await;
        let ids = body["dependency_ids"].as_array().unwrap();
        if !ids.is_empty() {
            dependent = Some(task_id.clone());
        }
    }
    let dependent = dependent.expect("one predecessor edge remains");

    let ready = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/available-tasks?project_id={project_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let ready = json_at(ready, StatusCode::OK).await;
    let items = ready["items"].as_array().unwrap();
    assert!(items.len() >= 2);
    let priorities: Vec<i64> = items
        .iter()
        .map(|item| item["task"]["priority"].as_i64().unwrap())
        .collect();
    let mut sorted = priorities.clone();
    sorted.sort_by(|left, right| right.cmp(left));
    assert_eq!(priorities, sorted);
    let waiting = items
        .iter()
        .find(|item| item["task"]["task_id"] == dependent)
        .expect("the dependent task is listed");
    assert_eq!(waiting["eligible"], false);
    assert!(
        waiting["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "dependency_incomplete")
    );

    let paused = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_task}/hold",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "reason": "coordination hold",
            "lease_disposition": "retain"
        }))
        .send()
        .await
        .unwrap();
    let paused = json_at(paused, StatusCode::OK).await;
    assert_eq!(paused["hold"]["lease_disposition"], "retain");
    assert!(paused["active_lease_id"].is_null());
    let agent_hold = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{right}/hold",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "reason": "agent must not pause",
            "lease_disposition": "retain"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(agent_hold, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
    let blocked_claim = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_task}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "2", "session_id": session_a }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(blocked_claim, StatusCode::CONFLICT).await["error"]["code"],
        "scheduling_held"
    );
    let resumed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_task}/resume",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "2", "reason": "lift the hold" }))
        .send()
        .await
        .unwrap();
    assert!(json_at(resumed, StatusCode::OK).await["hold"].is_null());
    let assigned = hub
        .client
        .put(format!(
            "{}/v1/workspaces/{workspace}/tasks/{held_task}/assignment",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "expected_revision": "3", "assignee_principal_id": _agent_a }))
        .send()
        .await
        .unwrap();
    let assigned = json_at(assigned, StatusCode::OK).await;
    assert_eq!(assigned["assigned_principal_id"], _agent_a);
    assert!(assigned["active_lease_id"].is_null());

    let repository_id = Uuid::new_v4();
    let same_tree = Uuid::new_v4();
    let other_tree = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.repositories (workspace_id, repository_id, name, revision)
         VALUES ($1, $2, 'coord', 1)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(repository_id)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.project_repositories (workspace_id, project_id, repository_id)
         VALUES ($1, $2, $3)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&project_id).unwrap())
    .bind(repository_id)
    .execute(&admin)
    .await
    .unwrap();
    for (tree, status) in [(same_tree, "verified"), (other_tree, "verified")] {
        sqlx::query(
            "INSERT INTO aw.worktrees (
                workspace_id, worktree_id, repository_id, identity_evidence, observed_at, verification_status
             ) VALUES ($1, $2, $3, '{\"source\":\"fixture\"}'::jsonb, clock_timestamp(), $4)",
        )
        .bind(Uuid::parse_str(&workspace).unwrap())
        .bind(tree)
        .bind(repository_id)
        .bind(status)
        .execute(&admin)
        .await
        .unwrap();
    }

    let resource = json!({
        "repository_id": repository_id.to_string(),
        "kind": "file",
        "path": "src/lib.rs",
        "access": "exclusive"
    });
    let claimed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{claim_left}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_a,
            "resource_set": [resource]
        }))
        .send()
        .await
        .unwrap();
    let claimed = json_at(claimed, StatusCode::OK).await;
    assert_eq!(claimed["warnings"].as_array().unwrap().len(), 0);
    assert!(
        claimed["lease"]["expires_at"].as_str().unwrap() > claimed["server_time"].as_str().unwrap()
    );
    let conflicted = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{claim_right}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_b,
            "resource_set": [resource]
        }))
        .send()
        .await
        .unwrap();
    let conflicted = json_at(conflicted, StatusCode::CONFLICT).await;
    assert_eq!(conflicted["error"]["code"], "resource_conflict");
    let conflict_id = conflicted["error"]["details"]["conflict_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let assessment: String =
        sqlx::query_scalar("SELECT assessment FROM aw.resource_conflicts WHERE conflict_id = $1")
            .bind(Uuid::parse_str(&conflict_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(assessment, "indeterminate");
    let agent_override = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/conflicts/{conflict_id}/override",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "reason": "an agent cannot authorize this",
            "task_id": claim_right
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(agent_override, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
    let overridden = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/conflicts/{conflict_id}/override",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "reason": "human exception for this exact conflict",
            "task_id": claim_right
        }))
        .send()
        .await
        .unwrap();
    let overridden = json_at(overridden, StatusCode::OK).await;
    let override_id = overridden["override_id"].as_str().unwrap();
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.resource_conflict_overrides o
         JOIN aw.audit_records a
           ON a.workspace_id = o.workspace_id AND a.audit_id = o.audit_id
          AND a.actor_principal_id = o.authorized_by_principal_id
          AND a.target_id = o.conflict_id
         WHERE o.override_id = $1 AND length(btrim(o.reason)) > 0",
    )
    .bind(Uuid::parse_str(override_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(audits, 1);
    let retried = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{claim_right}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_b,
            "override_id": override_id,
            "resource_set": [resource]
        }))
        .send()
        .await
        .unwrap();
    let retried = json_at(retried, StatusCode::OK).await;
    assert_eq!(retried["warnings"][0]["protection"], "advisory");
    let lease_id = retried["lease"]["lease_id"].as_str().unwrap().to_owned();
    let lock_id: Uuid = sqlx::query_scalar(
        "SELECT resource_lock_id FROM aw.resource_locks
         WHERE lease_id = $1 AND released_at IS NULL AND protection = 'advisory'",
    )
    .bind(Uuid::parse_str(&lease_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    let enforced: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.resource_locks WHERE protection = 'enforced'")
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(enforced, 0);
    let released = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{claim_right}/resource-locks/{lock_id}/release",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "2",
            "reason": "owner releases the advisory lock"
        }))
        .send()
        .await
        .unwrap();
    let released = json_at(released, StatusCode::OK).await;
    assert_eq!(released["status"], "released");
    assert_eq!(released["protection"], "advisory");
    let still: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.resource_locks WHERE resource_lock_id = $1 AND released_at IS NULL",
    )
    .bind(lock_id)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(still, 0);

    let acquire_owner = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Acquire owner",
        0,
    )
    .await;
    let acquire_rival = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Acquire rival",
        0,
    )
    .await;
    let claimed_owner = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_a
        }))
        .send()
        .await
        .unwrap();
    let claimed_owner = json_at(claimed_owner, StatusCode::OK).await;
    let owner_revision = claimed_owner["task"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_attempt = claimed_owner["lease"]["attempt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_lease = claimed_owner["lease"]["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_generation = claimed_owner["lease"]["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    let listed_empty = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_a}"))
        .send()
        .await
        .unwrap();
    let listed_empty = json_at(listed_empty, StatusCode::OK).await;
    assert_eq!(listed_empty["items"].as_array().unwrap().len(), 0);
    let acquire_resource = json!({
        "repository_id": repository_id.to_string(),
        "kind": "file",
        "path": "src/acquire.rs",
        "access": "exclusive"
    });
    let acquire_key = Uuid::new_v4().to_string();
    let acquire_body = json!({
        "expected_revision": owner_revision,
        "ownership": {
            "attempt_id": owner_attempt,
            "lease_id": owner_lease,
            "generation": owner_generation
        },
        "resources": [acquire_resource]
    });
    let acquired = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", &acquire_key)
        .json(&acquire_body)
        .send()
        .await
        .unwrap();
    assert_eq!(acquired.status(), StatusCode::CREATED);
    let acquired = acquired.json::<Value>().await.unwrap();
    assert_eq!(acquired["locks"].as_array().unwrap().len(), 1);
    assert_eq!(acquired["locks"][0]["protection"], "advisory");
    assert_eq!(acquired["locks"][0]["status"], "active");
    assert_eq!(acquired["warnings"].as_array().unwrap().len(), 0);
    let acquired_lock = acquired["locks"][0]["resource_lock_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let replayed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", &acquire_key)
        .json(&acquire_body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        replayed.headers()["idempotent-replay"].to_str().unwrap(),
        "true"
    );
    let replayed = json_at(replayed, StatusCode::CREATED).await;
    assert_eq!(replayed["locks"][0]["resource_lock_id"], acquired_lock);
    let after_acquire = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_a}"))
        .send()
        .await
        .unwrap();
    let after_acquire = json_at(after_acquire, StatusCode::OK).await;
    let mut self_overlap_body = acquire_body.clone();
    self_overlap_body["expected_revision"] = after_acquire["revision"].clone();
    let self_overlap = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&self_overlap_body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(self_overlap, StatusCode::CONFLICT).await["error"]["code"],
        "resource_conflict"
    );
    let conflicted_key = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", &acquire_key)
        .json(&json!({
            "expected_revision": owner_revision,
            "ownership": {
                "attempt_id": owner_attempt,
                "lease_id": owner_lease,
                "generation": owner_generation
            },
            "resources": [{
                "repository_id": repository_id.to_string(),
                "kind": "file",
                "path": "src/other.rs",
                "access": "exclusive"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(conflicted_key, StatusCode::CONFLICT).await["error"]["code"],
        "idempotency_conflict"
    );
    let listed = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let listed = json_at(listed, StatusCode::OK).await;
    assert_eq!(listed["items"][0]["resource_lock_id"], acquired_lock);
    assert_eq!(listed["items"][0]["status"], "active");
    let stale = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": owner_revision,
            "ownership": {
                "attempt_id": owner_attempt,
                "lease_id": owner_lease,
                "generation": owner_generation
            },
            "resources": [{
                "repository_id": repository_id.to_string(),
                "kind": "file",
                "path": "src/stale.rs",
                "access": "exclusive"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(stale, StatusCode::CONFLICT).await["error"]["code"],
        "revision_conflict"
    );
    let claimed_rival = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_rival}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_b
        }))
        .send()
        .await
        .unwrap();
    let claimed_rival = json_at(claimed_rival, StatusCode::OK).await;
    let stolen = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": claimed_owner["task"]["revision"],
            "ownership": {
                "attempt_id": owner_attempt,
                "lease_id": owner_lease,
                "generation": owner_generation
            },
            "resources": [{
                "repository_id": repository_id.to_string(),
                "kind": "file",
                "path": "src/stolen.rs",
                "access": "exclusive"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(stolen, StatusCode::CONFLICT).await["error"]["code"],
        "stale_fence"
    );
    let overlapped = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_rival}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": claimed_rival["task"]["revision"],
            "ownership": {
                "attempt_id": claimed_rival["lease"]["attempt_id"],
                "lease_id": claimed_rival["lease"]["lease_id"],
                "generation": claimed_rival["lease"]["generation"]
            },
            "resources": [acquire_resource]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(overlapped, StatusCode::CONFLICT).await["error"]["code"],
        "resource_conflict"
    );
    let anonymous = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(anonymous, StatusCode::UNAUTHORIZED).await["error"]["code"],
        "authentication_required"
    );
    let missing_key = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .json(&acquire_body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(missing_key, StatusCode::PRECONDITION_FAILED).await["error"]["code"],
        "precondition_required"
    );
    let current = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_a}"))
        .send()
        .await
        .unwrap();
    let current = json_at(current, StatusCode::OK).await;
    let held_acquire = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/hold",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": current["revision"],
            "reason": "hold before another lock set",
            "lease_disposition": "retain"
        }))
        .send()
        .await
        .unwrap();
    json_at(held_acquire, StatusCode::OK).await;
    let after_hold = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_a}"))
        .send()
        .await
        .unwrap();
    let after_hold = json_at(after_hold, StatusCode::OK).await;
    let blocked_hold = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{acquire_owner}/resource-locks",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": after_hold["revision"],
            "ownership": {
                "attempt_id": owner_attempt,
                "lease_id": owner_lease,
                "generation": owner_generation
            },
            "resources": [{
                "repository_id": repository_id.to_string(),
                "kind": "file",
                "path": "src/held.rs",
                "access": "exclusive"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(blocked_hold, StatusCode::CONFLICT).await["error"]["code"],
        "scheduling_held"
    );

    let fenced_left = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Fence left",
        0,
    )
    .await;
    let fenced_right = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Fence right",
        0,
    )
    .await;
    let same = json!({
        "repository_id": repository_id.to_string(),
        "kind": "file",
        "path": "src/main.rs",
        "access": "exclusive",
        "worktree_id": same_tree.to_string()
    });
    let distinct = json!({
        "repository_id": repository_id.to_string(),
        "kind": "file",
        "path": "src/main.rs",
        "access": "exclusive",
        "worktree_id": other_tree.to_string()
    });
    let same_claim = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{fenced_left}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_a,
            "resource_set": [same]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(same_claim, StatusCode::OK).await["warnings"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let warned = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{fenced_right}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "expected_revision": "1",
            "session_id": session_b,
            "resource_set": [distinct]
        }))
        .send()
        .await
        .unwrap();
    let warned = json_at(warned, StatusCode::OK).await;
    assert_eq!(warned["warnings"][0]["state"], "warning");
    assert_eq!(warned["warnings"][0]["protection"], "advisory");

    let race_gate = Arc::new(Barrier::new(2));
    let race = |task_id: String, token: String, session: String, gate: Arc<Barrier>| {
        let workspace = workspace.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        let repository = repository_id.to_string();
        async move {
            gate.wait().await;
            client
                .post(format!(
                    "{base}/v1/workspaces/{workspace}/tasks/{task_id}/claim"
                ))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/json")
                .header("Authorization", format!("Bearer {token}"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({
                    "expected_revision": "1",
                    "session_id": session,
                    "resource_set": [{
                        "repository_id": repository,
                        "kind": "directory",
                        "path": "docs/**",
                        "access": "exclusive",
                        "worktree_id": same_tree.to_string()
                    }]
                }))
                .send()
                .await
                .unwrap()
        }
    };
    let race_left = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Race left",
        0,
    )
    .await;
    let race_right = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Race right",
        0,
    )
    .await;
    let (one, two) = tokio::join!(
        race(race_left, token_a, session_a, Arc::clone(&race_gate)),
        race(race_right, token_b, session_b, race_gate)
    );
    let mut race_status = Vec::new();
    for response in [one, two] {
        race_status.push(response.status());
        let _ = response.text().await;
    }
    race_status.sort();
    assert_eq!(race_status, [StatusCode::OK, StatusCode::CONFLICT]);
    let active_docs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.resource_locks l
         JOIN aw.resource_claims c
           ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
         WHERE l.released_at IS NULL AND c.selector = 'docs/**'",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(active_docs, 1);
    OwnedTransitions {
        hub: &hub,
        admin: &admin,
        cookie: &cookie,
        csrf: &csrf,
        workspace: &workspace,
        project: &project_id,
        expires: &expires,
    }
    .run()
    .await;
}

/// One agent with an open session and a direct grant on the coordination project.
struct Worker {
    principal: Uuid,
    token: String,
    session: String,
}

struct Attempt {
    task: String,
    revision: i64,
    ownership: Value,
}

struct OwnedTransitions<'a> {
    hub: &'a Hub,
    admin: &'a PgPool,
    cookie: &'a str,
    csrf: &'a str,
    workspace: &'a str,
    project: &'a str,
    expires: &'a str,
}

const WORKER_SCOPES: [&str; 8] = [
    "workspace.read",
    "agents.session",
    "tasks.read",
    "tasks.claim",
    "tasks.update",
    "tasks.renew",
    "tasks.checkpoint",
    "tasks.handoff",
];

impl OwnedTransitions<'_> {
    fn id(&self) -> Uuid {
        Uuid::parse_str(self.workspace).unwrap()
    }

    /// `None` calls as the workspace owner in the browser.
    async fn call(
        &self,
        bearer: Option<&str>,
        method: reqwest::Method,
        path: &str,
        key: Uuid,
        body: &Value,
    ) -> (StatusCode, bool, Value) {
        let request = self
            .hub
            .client
            .request(
                method,
                format!("{}/v1/workspaces/{}{path}", self.hub.base, self.workspace),
            )
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Idempotency-Key", key.to_string())
            .json(body);
        let request = match bearer {
            Some(token) => request.bearer_auth(token),
            None => request
                .header("Origin", ORIGIN)
                .header("Cookie", self.cookie)
                .header("X-AW-CSRF", self.csrf),
        };
        let response = request.send().await.unwrap();
        let status = response.status();
        let replay = response.headers().contains_key("idempotent-replay");
        (status, replay, response.json().await.unwrap())
    }

    async fn post(&self, bearer: Option<&str>, path: &str, body: &Value) -> (StatusCode, Value) {
        let (status, _, value) = self
            .call(bearer, reqwest::Method::POST, path, Uuid::new_v4(), body)
            .await;
        (status, value)
    }

    async fn created(&self, path: &str, body: &Value) -> Value {
        let (status, value) = self.post(None, path, body).await;
        assert_eq!(status, StatusCode::CREATED, "{path}: {value}");
        value
    }

    async fn worker(&self, name: &str, scopes: &[&str], granted: bool) -> Worker {
        let agent = self
            .created("/agents", &json!({"display_name": name}))
            .await;
        let agent = agent["agent_id"].as_str().unwrap().to_owned();
        let issued = self
            .created(
                "/credentials",
                &json!({
                    "principal_id": agent,
                    "authority": {"scopes": scopes},
                    "expires_at": self.expires,
                }),
            )
            .await;
        let token = issued["token"].as_str().unwrap().to_owned();
        let (status, session) = self
            .post(
                Some(&token),
                &format!("/agents/{agent}/sessions"),
                &json!({"negotiation": {
                    "client_kind": "cli",
                    "client_version": "0.1.0",
                    "versions": ["1.0"],
                    "capabilities": ["tasks.claim"],
                }}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{session}");
        if granted {
            let scopes: Vec<&str> = WORKER_SCOPES
                .into_iter()
                .filter(|scope| scope.starts_with("tasks."))
                .collect();
            self.created(
                &format!("/projects/{}/grants", self.project),
                &json!({
                    "principal_id": agent,
                    "authority": {"scopes": scopes},
                    "reason": "Authorize the owned transition fixture",
                }),
            )
            .await;
        }
        Worker {
            principal: Uuid::parse_str(&agent).unwrap(),
            token,
            session: session["session_id"].as_str().unwrap().to_owned(),
        }
    }

    async fn task(&self, title: &str) -> String {
        self.created(
            "/tasks",
            &json!({
                "project_id": self.project,
                "title": title,
                "description": "Owned transition fixture.",
                "priority": 0,
                "acceptance_criteria": ["the owner decides"],
            }),
        )
        .await["task_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn claim(&self, worker: &Worker, task: String) -> Attempt {
        let (status, claimed) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{task}/claim"),
                &json!({"expected_revision": "1", "session_id": worker.session}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        Attempt {
            task,
            revision: 2,
            ownership: json!({
                "attempt_id": claimed["lease"]["attempt_id"],
                "lease_id": claimed["lease"]["lease_id"],
                "generation": claimed["lease"]["generation"],
            }),
        }
    }

    async fn attempt(&self, worker: &Worker, title: &str) -> Attempt {
        let task = self.task(title).await;
        self.claim(worker, task).await
    }

    async fn context(&self, worker: &Worker, task: &str) -> String {
        let path = format!("/tasks/{task}/context");
        let (status, _, context) = self
            .call(
                Some(&worker.token),
                reqwest::Method::GET,
                &path,
                Uuid::new_v4(),
                &Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{context}");
        context["context_version"].as_str().unwrap().to_owned()
    }

    /// State, revision, open blockers and live leases of a task.
    async fn standing(&self, task: &str) -> (String, i64, i64, i64) {
        sqlx::query_as(
            "SELECT t.state, t.revision::bigint,
                (SELECT count(*) FROM aw.task_blockers b WHERE b.workspace_id = t.workspace_id
                   AND b.task_id = t.task_id AND b.resolved_at IS NULL),
                (SELECT count(*) FROM aw.task_leases l WHERE l.workspace_id = t.workspace_id
                   AND l.task_id = t.task_id AND l.ended_at IS NULL)
             FROM aw.tasks t WHERE t.workspace_id = $1 AND t.task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn events(&self, operation: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT event_type FROM aw.outbox_events
             WHERE workspace_id = $1 AND operation_id = $2 ORDER BY event_position",
        )
        .bind(self.id())
        .bind(operation)
        .fetch_all(self.admin)
        .await
        .unwrap()
    }

    async fn audit(&self, operation: Uuid) -> (String, String, Option<String>) {
        sqlx::query_as(
            "SELECT action, result, reason FROM aw.audit_records
             WHERE workspace_id = $1 AND operation_id = $2",
        )
        .bind(self.id())
        .bind(operation)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn open_blocker(&self, task: &str, opened_by: Uuid, reason: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.task_blockers (workspace_id, blocker_id, task_id,
                 opened_by_principal_id, reason, created_at)
             VALUES ($1, $2, $3, $4, $5, clock_timestamp())",
        )
        .bind(self.id())
        .bind(id)
        .bind(Uuid::parse_str(task).unwrap())
        .bind(opened_by)
        .bind(reason)
        .execute(self.admin)
        .await
        .unwrap();
        id
    }

    async fn resolver(&self, blocker: Uuid) -> Option<Uuid> {
        sqlx::query_scalar(
            "SELECT resolved_by_principal_id FROM aw.task_blockers
             WHERE workspace_id = $1 AND blocker_id = $2",
        )
        .bind(self.id())
        .bind(blocker)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn refused(
        &self,
        bearer: Option<&str>,
        path: &str,
        body: &Value,
        status: StatusCode,
        code: &str,
    ) {
        let (actual, value) = self.post(bearer, path, body).await;
        assert_eq!(actual, status, "{path} {body}: {value}");
        assert_eq!(value["error"]["code"], code, "{path} {body}");
    }

    async fn run(&self) {
        let worker = self.worker("Transitions", &WORKER_SCOPES, true).await;
        let peer = self.worker("Peer", &WORKER_SCOPES, true).await;
        self.block_and_unblock(&worker, &peer).await;
        self.release_and_fail(&worker).await;
        self.access(&worker).await;
        self.races(&worker, &peer).await;
        self.decisions(&worker, &peer).await;
        self.update_and_retry(&worker).await;
    }

    async fn block_and_unblock(&self, worker: &Worker, peer: &Worker) {
        let task = self.task("Blocked by its owner").await;
        // What a claim refused for quota leaves behind, for the same agent.
        let quota = self
            .open_blocker(&task, worker.principal, "quota pool exhausted")
            .await;
        let attempt = self.claim(worker, task).await;
        let bearer = Some(worker.token.as_str());
        let task = attempt.task.as_str();
        let block = format!("/tasks/{task}/block");
        let unblock = format!("/tasks/{task}/unblock");
        let body = json!({
            "ownership": attempt.ownership,
            "expected_revision": "2",
            "reason": "Waiting for the schema decision",
        });
        let claimed = ("claimed".to_owned(), 2, 1, 1);

        let mut generation = body.clone();
        generation["ownership"]["generation"] = json!("2");
        let mut lease = body.clone();
        lease["ownership"]["lease_id"] = json!(Uuid::new_v4().to_string());
        let mut revision = body.clone();
        revision["expected_revision"] = json!("1");
        let conflict = StatusCode::CONFLICT;
        self.refused(bearer, &block, &generation, conflict, "stale_fence")
            .await;
        self.refused(bearer, &block, &lease, conflict, "stale_fence")
            .await;
        self.refused(bearer, &block, &revision, conflict, "revision_conflict")
            .await;
        // Knowing the fence is not holding it, for another agent or for the human owner.
        for other in [Some(peer.token.as_str()), None] {
            self.refused(other, &block, &body, conflict, "stale_fence")
                .await;
            // A foreign caller is not told that the revision is stale as well.
            self.refused(other, &block, &revision, conflict, "stale_fence")
                .await;
        }
        for (field, value) in [
            ("reason", json!("  ")),
            ("reason", json!("x".repeat(1001))),
            ("reason", Value::Null),
            ("expected_revision", json!("02")),
            ("release_for_recovery", Value::Null),
            ("context_version", json!("undeclared-in-this-body")),
        ] {
            let mut malformed = body.clone();
            malformed[field] = value;
            self.refused(
                bearer,
                &block,
                &malformed,
                StatusCode::BAD_REQUEST,
                "invalid_request",
            )
            .await;
        }
        assert_eq!(self.standing(task).await, claimed);

        let key = Uuid::new_v4();
        let post = reqwest::Method::POST;
        let (status, replay, blocked) = self.call(bearer, post.clone(), &block, key, &body).await;
        assert_eq!((status, replay), (StatusCode::OK, false), "{blocked}");
        assert_eq!(blocked["status"], "blocked");
        assert_eq!(blocked["revision"], "3");
        assert_eq!(blocked["active_lease_id"], attempt.ownership["lease_id"]);
        assert_eq!(self.events(key).await, ["task.changed"]);
        assert_eq!(
            self.audit(key).await,
            (
                "tasks.update".to_owned(),
                "succeeded".to_owned(),
                Some("Waiting for the schema decision".to_owned())
            )
        );
        let again = self.call(bearer, post.clone(), &block, key, &body).await;
        assert_eq!(again, (StatusCode::OK, true, blocked));
        let mut other_intent = body.clone();
        other_intent["release_for_recovery"] = json!(true);
        let (status, _, value) = self
            .call(bearer, post.clone(), &block, key, &other_intent)
            .await;
        assert_eq!(status, conflict);
        assert_eq!(value["error"]["code"], "idempotency_conflict");
        assert_eq!(self.standing(task).await, ("blocked".to_owned(), 3, 2, 1));
        let own: Uuid = sqlx::query_scalar(
            "SELECT blocker_id FROM aw.task_blockers WHERE workspace_id = $1 AND task_id = $2
             AND opened_by_principal_id = $3 AND reason = 'Waiting for the schema decision'",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .bind(worker.principal)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let mut twice = body.clone();
        twice["expected_revision"] = json!("3");
        self.refused(bearer, &block, &twice, conflict, "invalid_transition")
            .await;

        let resume = |revision: i64, context: &str| {
            json!({
                "ownership": attempt.ownership,
                "expected_revision": revision.to_string(),
                "context_version": context,
                "reason": "The decision is recorded",
            })
        };
        let context = self.context(worker, task).await;
        let ready = resume(3, &context);
        self.refused(Some(&peer.token), &unblock, &ready, conflict, "stale_fence")
            .await;
        self.refused(
            bearer,
            &unblock,
            &resume(2, &context),
            conflict,
            "revision_conflict",
        )
        .await;
        self.refused(
            bearer,
            &unblock,
            &resume(3, "an-outdated-context-version"),
            conflict,
            "context_stale",
        )
        .await;

        // A blocker that somebody else raised in this attempt is not the owner's to clear.
        let foreign = self
            .open_blocker(task, peer.principal, "quarantine is due")
            .await;
        self.refused(bearer, &unblock, &ready, conflict, "invalid_transition")
            .await;
        assert_eq!(self.resolver(own).await, None);
        assert_eq!(self.resolver(foreign).await, None);
        sqlx::query(
            "UPDATE aw.task_blockers SET resolved_at = clock_timestamp(),
                 resolved_by_principal_id = $3
             WHERE workspace_id = $1 AND blocker_id = $2",
        )
        .bind(self.id())
        .bind(foreign)
        .bind(peer.principal)
        .execute(self.admin)
        .await
        .unwrap();

        // A dependency edit would end the attempt, so the edge is put there directly.
        let predecessor = Uuid::parse_str(&self.task("Unfinished").await).unwrap();
        sqlx::query(
            "INSERT INTO aw.task_dependencies (workspace_id, task_id, predecessor_task_id,
                 added_by_principal_id, created_at) VALUES ($1, $2, $3, $4, clock_timestamp())",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .bind(predecessor)
        .bind(worker.principal)
        .execute(self.admin)
        .await
        .unwrap();
        self.refused(bearer, &unblock, &ready, conflict, "dependency_incomplete")
            .await;
        sqlx::query("DELETE FROM aw.task_dependencies WHERE predecessor_task_id = $1")
            .bind(predecessor)
            .execute(self.admin)
            .await
            .unwrap();

        let (status, held) = self
            .post(
                None,
                &format!("/tasks/{task}/hold"),
                &json!({
                    "expected_revision": "3",
                    "reason": "Pause",
                    "lease_disposition": "retain",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        let context = self.context(worker, task).await;
        self.refused(
            bearer,
            &unblock,
            &resume(4, &context),
            conflict,
            "scheduling_held",
        )
        .await;
        let (status, resumed) = self
            .post(
                None,
                &format!("/tasks/{task}/resume"),
                &json!({"expected_revision": "4", "reason": "Go on"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{resumed}");
        assert_eq!(resumed["status"], "blocked", "a resume is no unblock");

        let context = self.context(worker, task).await;
        let key = Uuid::new_v4();
        let ready = resume(5, &context);
        let (status, _, working) = self.call(bearer, post.clone(), &unblock, key, &ready).await;
        assert_eq!(status, StatusCode::OK, "{working}");
        assert_eq!(working["status"], "working");
        assert_eq!(self.events(key).await, ["task.changed"]);
        assert_eq!(
            self.audit(key).await.2.as_deref(),
            Some("The decision is recorded")
        );
        assert_eq!(self.resolver(own).await, Some(worker.principal));
        assert_eq!(
            self.resolver(quota).await,
            None,
            "not raised in this attempt"
        );
        assert_eq!(self.standing(task).await, ("working".to_owned(), 6, 1, 1));
        // The old context no longer matches, yet a repeat is a read of the receipt.
        let again = self.call(bearer, post, &unblock, key, &ready).await;
        assert_eq!(again, (StatusCode::OK, true, working));
        let context = self.context(worker, task).await;
        self.refused(
            bearer,
            &unblock,
            &resume(6, &context),
            conflict,
            "invalid_transition",
        )
        .await;
    }

    async fn package(&self, task: &str) -> (String, String, Option<Uuid>, bool, i64) {
        sqlx::query_as(
            "SELECT p.state, p.observed_loss_cause, p.checkpoint_id,
                 t.current_recovery_id IS NOT DISTINCT FROM p.recovery_package_id,
                 (SELECT count(*) FROM aw.jobs j WHERE j.workspace_id = p.workspace_id
                    AND j.job_kind = 'task_recovery' AND j.dedup_key = p.attempt_id::text)
             FROM aw.recovery_packages p JOIN aw.tasks t USING (workspace_id, task_id)
             WHERE p.workspace_id = $1 AND p.task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn release_and_fail(&self, worker: &Worker) {
        let bearer = Some(worker.token.as_str());
        let post = reqwest::Method::POST;
        let conflict = StatusCode::CONFLICT;
        let attempt = self.attempt(worker, "Blocked and released").await;
        let block = format!("/tasks/{}/block", attempt.task);
        let body = json!({
            "ownership": attempt.ownership,
            "expected_revision": attempt.revision.to_string(),
            "reason": "Needs another machine",
            "release_for_recovery": true,
        });
        let key = Uuid::new_v4();
        let (status, _, released) = self.call(bearer, post.clone(), &block, key, &body).await;
        assert_eq!(status, StatusCode::OK, "{released}");
        assert_eq!(released["status"], "worker_lost");
        assert_eq!(released["active_lease_id"], Value::Null);
        assert_eq!(
            self.events(key).await,
            ["lease.released", "task.worker_lost", "recovery.changed"]
        );
        let lost = ("worker_lost".to_owned(), 3, 1, 0);
        assert_eq!(self.standing(&attempt.task).await, lost);
        assert_eq!(
            self.package(&attempt.task).await,
            ("blocked".to_owned(), "released".to_owned(), None, true, 1)
        );
        let mut late = body.clone();
        late["expected_revision"] = json!("3");
        self.refused(bearer, &block, &late, conflict, "stale_fence")
            .await;
        let again = self.call(bearer, post.clone(), &block, key, &body).await;
        assert_eq!(again, (StatusCode::OK, true, released));
        assert_eq!(self.standing(&attempt.task).await, lost);

        // Failing a blocked attempt with its checkpoint, under a hold.
        let attempt = self.attempt(worker, "Failed").await;
        let task = attempt.task.as_str();
        let (status, saved) = self
            .post(
                bearer,
                &format!("/tasks/{task}/checkpoints"),
                &json!({
                    "ownership": attempt.ownership,
                    "expected_revision": "2",
                    "completed": ["claimed"],
                    "current": "reproduced the defect",
                    "remaining": ["fix it"],
                    "dirty_state": "unknown",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        let checkpoint = saved["checkpoint_id"].clone();
        let (status, blocked) = self
            .post(
                bearer,
                &format!("/tasks/{task}/block"),
                &json!({
                    "ownership": attempt.ownership,
                    "expected_revision": "3",
                    "reason": "The library is broken",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{blocked}");
        let (status, held) = self
            .post(
                None,
                &format!("/tasks/{task}/hold"),
                &json!({
                    "expected_revision": "4",
                    "reason": "Pause",
                    "lease_disposition": "retain",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{held}");
        let fail = format!("/tasks/{task}/fail");
        let body = json!({
            "ownership": attempt.ownership,
            "expected_revision": "5",
            "reason": "No way around the library",
            "checkpoint_id": checkpoint,
        });
        let mut unknown = body.clone();
        unknown["checkpoint_id"] = json!(Uuid::new_v4().to_string());
        self.refused(bearer, &fail, &unknown, conflict, "invalid_transition")
            .await;
        let mut stale = body.clone();
        stale["expected_revision"] = json!("4");
        self.refused(bearer, &fail, &stale, conflict, "revision_conflict")
            .await;
        self.refused(None, &fail, &body, conflict, "stale_fence")
            .await;
        assert_eq!(self.standing(task).await, ("blocked".to_owned(), 5, 1, 1));
        let key = Uuid::new_v4();
        let (status, _, failed) = self.call(bearer, post.clone(), &fail, key, &body).await;
        assert_eq!(status, StatusCode::OK, "{failed}");
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["active_lease_id"], Value::Null);
        assert_eq!(
            self.events(key).await,
            ["lease.released", "task.changed", "recovery.changed"]
        );
        assert_eq!(self.standing(task).await, ("failed".to_owned(), 6, 1, 0));
        assert_eq!(
            self.package(task).await,
            (
                "blocked".to_owned(),
                "released".to_owned(),
                Uuid::parse_str(checkpoint.as_str().unwrap()).ok(),
                true,
                1
            )
        );
        let ended: (String, String, String) = sqlx::query_as(
            "SELECT l.state, l.end_reason, a.end_reason FROM aw.task_leases l
             JOIN aw.task_attempts a USING (workspace_id, attempt_id)
             WHERE l.workspace_id = $1 AND l.task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap();
        let reason = "No way around the library".to_owned();
        assert_eq!(ended, ("released".to_owned(), reason.clone(), reason));
        let again = self.call(bearer, post, &fail, key, &body).await;
        assert_eq!(again, (StatusCode::OK, true, failed));
        let mut late = body.clone();
        late["expected_revision"] = json!("6");
        self.refused(bearer, &fail, &late, conflict, "stale_fence")
            .await;
        self.refused(
            bearer,
            &format!("/tasks/{task}/claim"),
            &json!({"expected_revision": "6", "session_id": worker.session}),
            conflict,
            "scheduling_held",
        )
        .await;

        // The deadline ends ownership before any scanner does, and the refusal records it.
        let attempt = self.attempt(worker, "Past its deadline").await;
        let fail_path = format!("/tasks/{}/fail", attempt.task);
        let fail_body = json!({
            "ownership": attempt.ownership,
            "expected_revision": "2",
            "reason": "Too late",
        });
        self.after_deadline(
            &attempt.task,
            self.refused(bearer, &fail_path, &fail_body, conflict, "stale_fence"),
        )
        .await;
        assert_eq!(
            self.standing(&attempt.task).await,
            ("worker_lost".to_owned(), 3, 0, 0)
        );
    }

    async fn access(&self, worker: &Worker) {
        let attempt = self.attempt(worker, "Concealed").await;
        let outsider = self.worker("Outsider", &WORKER_SCOPES, false).await;
        let reader = self
            .worker(
                "Reader",
                &["workspace.read", "agents.session", "tasks.read"],
                true,
            )
            .await;
        let absent = Uuid::new_v4().to_string();
        let owned = json!({"ownership": attempt.ownership, "expected_revision": "2"});
        let with = |field: &str, value: &str| {
            let mut body = owned.clone();
            body[field] = json!(value);
            body
        };
        for (route, body) in [
            ("block", with("reason", "Concealed")),
            (
                "unblock",
                with("context_version", "a-context-version-value"),
            ),
            ("fail", with("reason", "Concealed")),
        ] {
            let mut answers = Vec::new();
            for task in [&attempt.task, &absent] {
                let (status, mut value) = self
                    .post(
                        Some(&outsider.token),
                        &format!("/tasks/{task}/{route}"),
                        &body,
                    )
                    .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{route}: {value}");
                value["error"]["request_id"] = Value::Null;
                value["request_id"] = Value::Null;
                answers.push(value);
            }
            assert_eq!(answers[0], answers[1], "{route} discloses a hidden task");
            self.refused(
                Some(&reader.token),
                &format!("/tasks/{}/{route}", attempt.task),
                &body,
                StatusCode::FORBIDDEN,
                "permission_denied",
            )
            .await;
        }
        assert_eq!(
            self.standing(&attempt.task).await,
            ("claimed".to_owned(), 2, 0, 1)
        );

        // The attempt is bound to the session that claimed it, not only to the token.
        sqlx::query(
            "UPDATE aw.agent_sessions SET ended_at = clock_timestamp(), end_reason = 'closed'
             WHERE workspace_id = $1 AND session_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&worker.session).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        self.refused(
            Some(&worker.token),
            &format!("/tasks/{}/block", attempt.task),
            &with("reason", "Session is gone"),
            StatusCode::CONFLICT,
            "stale_fence",
        )
        .await;
        sqlx::query(
            "UPDATE aw.agent_sessions SET ended_at = NULL, end_reason = NULL
             WHERE workspace_id = $1 AND session_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&worker.session).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
    }

    async fn races(&self, worker: &Worker, peer: &Worker) {
        let bearer = Some(worker.token.as_str());
        let post = reqwest::Method::POST;
        for round in 0..6 {
            // Block against fail at one revision: exactly one of them happens.
            let attempt = self.attempt(worker, &format!("Race {round}")).await;
            let body = json!({
                "ownership": attempt.ownership,
                "expected_revision": "2",
                "reason": "Raced",
            });
            let block = format!("/tasks/{}/block", attempt.task);
            let fail = format!("/tasks/{}/fail", attempt.task);
            let (blocked, failed) = tokio::join!(
                self.post(bearer, &block, &body),
                self.post(bearer, &fail, &body)
            );
            let (loser, code, state) = if blocked.0 == StatusCode::OK {
                (&failed, "revision_conflict", "blocked")
            } else {
                assert_eq!(failed.0, StatusCode::OK, "{failed:?} {blocked:?}");
                (&blocked, "stale_fence", "failed")
            };
            assert_eq!(loser.0, StatusCode::CONFLICT, "{loser:?}");
            assert_eq!(loser.1["error"]["code"], code);
            let standing = self.standing(&attempt.task).await;
            assert_eq!((standing.0.as_str(), standing.1), (state, 3));

            // One key sent twice at once blocks once.
            let attempt = self.attempt(worker, &format!("Twice {round}")).await;
            let body = json!({
                "ownership": attempt.ownership,
                "expected_revision": "2",
                "reason": "Raced",
            });
            let block = format!("/tasks/{}/block", attempt.task);
            let key = Uuid::new_v4();
            let (one, two) = tokio::join!(
                self.call(bearer, post.clone(), &block, key, &body),
                self.call(bearer, post.clone(), &block, key, &body)
            );
            assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK));
            assert_ne!(one.1, two.1, "one of them is the replay");
            assert_eq!(one.2, two.2);
            assert_eq!(
                self.standing(&attempt.task).await,
                ("blocked".to_owned(), 3, 1, 1)
            );

            // The holder blocks while another agent tries to fail the same attempt.
            let attempt = self.attempt(worker, &format!("Foreign {round}")).await;
            let body = json!({
                "ownership": attempt.ownership,
                "expected_revision": "2",
                "reason": "Raced",
            });
            let block = format!("/tasks/{}/block", attempt.task);
            let fail = format!("/tasks/{}/fail", attempt.task);
            let (mine, theirs) = tokio::join!(
                self.post(bearer, &block, &body),
                self.post(Some(&peer.token), &fail, &body)
            );
            assert_eq!(mine.0, StatusCode::OK, "{mine:?}");
            assert_eq!(theirs.0, StatusCode::CONFLICT, "{theirs:?}");
            assert_eq!(theirs.1["error"]["code"], "stale_fence");
        }
    }
}

/// Cancel, reopen and archive: decisions about a task that need no attempt of their own.
impl OwnedTransitions<'_> {
    async fn decide(&self, task: &str, verb: &str, revision: i64) -> (Uuid, Value) {
        let key = Uuid::new_v4();
        let path = format!("/tasks/{task}/{verb}");
        let body = ruling(revision);
        let post = reqwest::Method::POST;
        let (status, replay, value) = self.call(None, post, &path, key, &body).await;
        assert_eq!((status, replay), (StatusCode::OK, false), "{path}: {value}");
        (key, value)
    }

    async fn state(&self, task: &str) -> (String, i64) {
        let standing = self.standing(task).await;
        (standing.0, standing.1)
    }

    async fn needs(&self, task: &str, revision: i64, predecessors: &[&str]) {
        let (status, _, value) = self
            .call(
                None,
                reqwest::Method::PUT,
                &format!("/tasks/{task}/dependencies"),
                Uuid::new_v4(),
                &json!({
                    "expected_revision": revision.to_string(),
                    "predecessor_task_ids": predecessors,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
    }

    /// The workspace owner claims, starts and publishes. Leaves the task `working` at
    /// revision 4.
    async fn produced(&self, title: &str) -> (Attempt, Value) {
        let task = self.task(title).await;
        self.produce(task, 1).await
    }

    /// The same for a task that is ready at `revision`. Three revisions pass.
    async fn produce(&self, task: String, revision: i64) -> (Attempt, Value) {
        let (status, claimed) = self
            .post(
                None,
                &format!("/tasks/{task}/claim"),
                &json!({"expected_revision": revision.to_string()}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        let ownership = json!({
            "attempt_id": claimed["lease"]["attempt_id"],
            "lease_id": claimed["lease"]["lease_id"],
            "generation": claimed["lease"]["generation"],
        });
        let mut body = json!({
            "ownership": ownership,
            "expected_revision": (revision + 1).to_string(),
            "context_version": self.own_context(&task).await,
        });
        let (status, value) = self
            .post(None, &format!("/tasks/{task}/start"), &body)
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        body["expected_revision"] = json!((revision + 2).to_string());
        body["context_version"] = json!(self.own_context(&task).await);
        body["summary"] = json!("Finished");
        let (status, result) = self
            .post(None, &format!("/tasks/{task}/results"), &body)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{result}");
        let attempt = Attempt {
            task,
            revision: revision + 3,
            ownership,
        };
        (attempt, result["result_id"].clone())
    }

    /// A task that went all the way to `done`, at revision 5.
    async fn done(&self, title: &str) -> String {
        let (attempt, result) = self.produced(title).await;
        let task = attempt.task;
        let (status, value) = self
            .post(
                None,
                &format!("/tasks/{task}/complete"),
                &json!({
                    "expected_revision": "4",
                    "result_id": result,
                    "context_version": self.own_context(&task).await,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["status"], "done");
        task
    }

    async fn own_context(&self, task: &str) -> String {
        let (status, _, context) = self
            .call(
                None,
                reqwest::Method::GET,
                &format!("/tasks/{task}/context"),
                Uuid::new_v4(),
                &Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{context}");
        context["context_version"].as_str().unwrap().to_owned()
    }

    /// Runs `request` so that `task`'s live lease becomes overdue only after `request` is
    /// already queued on the workspace clock. That keeps the Hub's background lease
    /// maintenance loop from expiring the lease ahead of `request`, deterministically
    /// exercising the in-request deadline path.
    async fn after_deadline<T>(&self, task: &str, request: impl Future<Output = T>) -> T {
        let mut clock = self.admin.begin().await.unwrap();
        let blocker: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid() FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE",
        )
        .bind(self.id())
        .fetch_one(&mut *clock)
        .await
        .unwrap();
        let release = async {
            timeout(Duration::from_secs(5), async {
                loop {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (
                             SELECT 1 FROM pg_stat_activity
                             WHERE datname = current_database()
                               AND application_name = 'aw-hub-runtime'
                               AND $1 = ANY(pg_blocking_pids(pid))
                               AND query LIKE '%FROM aw.workspace_clocks%FOR UPDATE%'
                         )",
                    )
                    .bind(blocker)
                    .fetch_one(self.admin)
                    .await
                    .unwrap();
                    if waiting {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("request must wait on the workspace clock before the deadline passes");
            let updated = sqlx::query(
                "UPDATE aw.task_leases SET issued_at = clock_timestamp() - interval '2 minutes',
                     expires_at = clock_timestamp() - interval '1 second'
                 WHERE workspace_id = $1 AND task_id = $2 AND ended_at IS NULL",
            )
            .bind(self.id())
            .bind(Uuid::parse_str(task).unwrap())
            .execute(&mut *clock)
            .await
            .unwrap();
            assert_eq!(
                updated.rows_affected(),
                1,
                "expected one live lease to expire"
            );
            clock.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(request, release);
        result
    }

    /// State and end reason of the only lease of a task.
    async fn ended(&self, task: &str) -> (String, Option<String>) {
        sqlx::query_as(
            "SELECT state, end_reason FROM aw.task_leases WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    /// Facts about one object, with their versions, in the order of the stream.
    async fn facts(&self, operation: Uuid, aggregate: &str) -> Vec<(String, i64)> {
        sqlx::query_as(
            "SELECT event_type, aggregate_version::bigint FROM aw.outbox_events
             WHERE workspace_id = $1 AND operation_id = $2 AND aggregate_id = $3
             ORDER BY event_position",
        )
        .bind(self.id())
        .bind(operation)
        .bind(Uuid::parse_str(aggregate).unwrap())
        .fetch_all(self.admin)
        .await
        .unwrap()
    }

    async fn audited(&self, operation: Uuid, task: &str) -> Vec<(String, i64, Option<String>)> {
        sqlx::query_as(
            "SELECT action, target_version::bigint, reason FROM aw.audit_records
             WHERE workspace_id = $1 AND operation_id = $2 AND target_id = $3",
        )
        .bind(self.id())
        .bind(operation)
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_all(self.admin)
        .await
        .unwrap()
    }

    async fn recovery_jobs(&self, task: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT state FROM aw.jobs WHERE workspace_id = $1 AND job_kind = 'task_recovery'
             AND arguments ->> 'task_id' = $2",
        )
        .bind(self.id())
        .bind(task)
        .fetch_all(self.admin)
        .await
        .unwrap()
    }

    async fn decisions(&self, worker: &Worker, peer: &Worker) {
        self.cancel_active(worker).await;
        self.cancel_elsewhere(worker).await;
        self.reopen(worker, peer).await;
        self.reopen_reviewed().await;
        self.reopen_many().await;
        self.archive(worker).await;
        self.decision_access(worker).await;
        self.decision_races(worker).await;
    }

    /// A lock of the lease on a claim of its own, quarantined or not.
    async fn lock(&self, attempt: &Attempt, owner: Uuid, quarantined: bool) -> Uuid {
        let claim = Uuid::new_v4();
        let task = Uuid::parse_str(&attempt.task).unwrap();
        sqlx::query(
            "INSERT INTO aw.resource_claims (workspace_id, resource_claim_id, project_id, task_id,
                 resource_kind, selector, normalization_profile, access_mode, created_at)
             VALUES ($1, $2, $3, $4, 'logical', $5, 'v1', 'exclusive', clock_timestamp())",
        )
        .bind(self.id())
        .bind(claim)
        .bind(Uuid::parse_str(self.project).unwrap())
        .bind(task)
        .bind(claim.to_string())
        .execute(self.admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO aw.resource_locks (workspace_id, resource_lock_id, task_id,
                 resource_claim_id, lease_id, protection, acquired_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, 'advisory', clock_timestamp(),
                 clock_timestamp() + interval '2 minutes')",
        )
        .bind(self.id())
        .bind(Uuid::new_v4())
        .bind(task)
        .bind(claim)
        .bind(Uuid::parse_str(attempt.ownership["lease_id"].as_str().unwrap()).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        if quarantined {
            sqlx::query(
                "INSERT INTO aw.resource_quarantines (workspace_id, quarantine_id, task_id,
                     resource_claim_id, owner_principal_id, reason, created_at, review_due_at,
                     escalation_due_at)
                 VALUES ($1, $2, $3, $4, $5, 'unknown effect', clock_timestamp(),
                     clock_timestamp() + interval '1 hour', clock_timestamp() + interval '1 hour')",
            )
            .bind(self.id())
            .bind(Uuid::new_v4())
            .bind(task)
            .bind(claim)
            .bind(owner)
            .execute(self.admin)
            .await
            .unwrap();
        }
        claim
    }

    async fn locked(&self, claim: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT released_at IS NULL FROM aw.resource_locks
             WHERE workspace_id = $1 AND resource_claim_id = $2",
        )
        .bind(self.id())
        .bind(claim)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn cancel_active(&self, worker: &Worker) {
        let conflict = StatusCode::CONFLICT;
        let bearer = Some(worker.token.as_str());
        let attempt = self.attempt(worker, "Cancelled while claimed").await;
        let task = attempt.task.as_str();
        let free = self.lock(&attempt, worker.principal, false).await;
        let quarantined = self.lock(&attempt, worker.principal, true).await;
        let cancel = format!("/tasks/{task}/cancel");
        for (field, value) in [
            ("reason", json!(" ")),
            ("reason", json!("x".repeat(1001))),
            ("reason", Value::Null),
            ("expected_revision", json!(2)),
            ("expected_revision", json!("02")),
            ("ownership", attempt.ownership.clone()),
        ] {
            let mut malformed = ruling(2);
            malformed[field] = value;
            self.refused(
                None,
                &cancel,
                &malformed,
                StatusCode::BAD_REQUEST,
                "invalid_request",
            )
            .await;
        }
        self.refused(None, &cancel, &ruling(1), conflict, "revision_conflict")
            .await;
        assert_eq!(self.standing(task).await, ("claimed".to_owned(), 2, 0, 1));

        let (key, cancelled) = self.decide(task, "cancel", 2).await;
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(cancelled["revision"], "3");
        assert_eq!(cancelled["active_lease_id"], Value::Null);
        assert_eq!(
            self.events(key).await,
            [
                "lease.revoked",
                "recovery.changed",
                "recovery.changed",
                "task.changed"
            ]
        );
        assert_eq!(
            self.audit(key).await,
            (
                "tasks.cancel".to_owned(),
                "succeeded".to_owned(),
                Some("Decided".to_owned())
            )
        );
        assert_eq!(self.standing(task).await, ("cancelled".to_owned(), 3, 0, 0));
        assert_eq!(
            self.ended(task).await,
            ("revoked".to_owned(), Some("cancelled".to_owned()))
        );
        assert!(!self.locked(free).await);
        assert!(self.locked(quarantined).await, "waits for its disposition");
        // The evidence is kept, but nobody is asked to recover it.
        assert_eq!(
            self.package(task).await,
            ("closed".to_owned(), "revoked".to_owned(), None, true, 1)
        );
        assert_eq!(self.recovery_jobs(task).await, ["cancelled"]);

        // The former owner has nothing left to write with.
        self.refused(
            bearer,
            &format!("/tasks/{task}/fail"),
            &json!({"ownership": attempt.ownership, "expected_revision": "3", "reason": "Late"}),
            conflict,
            "stale_fence",
        )
        .await;
        let post = reqwest::Method::POST;
        let again = self
            .call(None, post.clone(), &cancel, key, &ruling(2))
            .await;
        assert_eq!(again, (StatusCode::OK, true, cancelled));
        let (status, _, value) = self.call(None, post, &cancel, key, &ruling(3)).await;
        assert_eq!(status, conflict);
        assert_eq!(value["error"]["code"], "idempotency_conflict");
        self.refused(None, &cancel, &ruling(3), conflict, "invalid_transition")
            .await;
        self.refused(
            bearer,
            &format!("/tasks/{task}/claim"),
            &json!({"expected_revision": "3", "session_id": worker.session}),
            conflict,
            "invalid_transition",
        )
        .await;
        assert_eq!(self.state(task).await, ("cancelled".to_owned(), 3));
    }

    async fn cancel_elsewhere(&self, worker: &Worker) {
        let conflict = StatusCode::CONFLICT;
        let task = self.task("Cancelled before any work").await;
        let (key, _) = self.decide(&task, "cancel", 1).await;
        assert_eq!(self.events(key).await, ["task.changed"]);
        assert_eq!(self.state(&task).await, ("cancelled".to_owned(), 2));

        // The deadline came first, so the lease expired and was not revoked.
        let attempt = self.attempt(worker, "Cancelled past its deadline").await;
        let (key, _) = self
            .after_deadline(&attempt.task, self.decide(&attempt.task, "cancel", 2))
            .await;
        assert_eq!(
            self.events(key).await,
            [
                "lease.expired",
                "task.worker_lost",
                "recovery.changed",
                "recovery.changed",
                "task.changed"
            ]
        );
        assert_eq!(
            self.facts(key, &attempt.task).await,
            [
                ("task.worker_lost".to_owned(), 3),
                ("task.changed".to_owned(), 4)
            ]
        );
        assert_eq!(self.state(&attempt.task).await, ("cancelled".to_owned(), 4));
        assert_eq!(self.ended(&attempt.task).await.0, "expired");
        assert_eq!(self.package(&attempt.task).await.0, "closed");

        // Already lost: the open package is closed with the task.
        let attempt = self.attempt(worker, "Cancelled in recovery").await;
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{}/block", attempt.task),
                &json!({
                    "ownership": attempt.ownership,
                    "expected_revision": "2",
                    "reason": "Released",
                    "release_for_recovery": true,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let (key, _) = self.decide(&attempt.task, "cancel", 3).await;
        assert_eq!(self.events(key).await, ["recovery.changed", "task.changed"]);
        assert_eq!(self.package(&attempt.task).await.0, "closed");
        assert_eq!(self.recovery_jobs(&attempt.task).await, ["cancelled"]);

        // In review: the open request goes, and no verdict can be given on it any more.
        let (attempt, result) = self.produced("Cancelled in review").await;
        let task = attempt.task.as_str();
        let (status, review) = self
            .post(
                None,
                &format!("/tasks/{task}/reviews"),
                &json!({
                    "expected_revision": attempt.revision.to_string(),
                    "result_id": result,
                    "context_version": self.own_context(task).await,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{review}");
        assert_eq!(self.state(task).await, ("review".to_owned(), 5));
        let review = review["review_id"].as_str().unwrap();
        let (key, cancelled) = self.decide(task, "cancel", 5).await;
        assert_eq!(cancelled["result_id"], result, "the result is history");
        assert_eq!(self.events(key).await, ["review.changed", "task.changed"]);
        assert_eq!(
            self.facts(key, review).await,
            [("review.changed".to_owned(), 1)]
        );
        self.refused(
            None,
            &format!("/tasks/{task}/reviews/{review}/submit"),
            &json!({
                "expected_revision": "1",
                "expected_task_revision": "6",
                "result_id": result,
                "verdict": "approved",
                "findings": "Too late",
                "evidence": [],
            }),
            conflict,
            "invalid_transition",
        )
        .await;

        // A hold does not keep a task from being cancelled, and outlives it.
        let attempt = self.attempt(worker, "Cancelled under a hold").await;
        let task = attempt.task.as_str();
        let (status, value) = self
            .post(
                None,
                &format!("/tasks/{task}/hold"),
                &json!({
                    "expected_revision": "2",
                    "reason": "Pause",
                    "lease_disposition": "retain",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let (_, cancelled) = self.decide(task, "cancel", 3).await;
        assert_eq!(cancelled["hold"]["reason"], "Pause");
        let (_, reopened) = self.decide(task, "reopen", 4).await;
        assert_eq!(reopened["status"], "todo");
        self.refused(
            Some(&worker.token),
            &format!("/tasks/{task}/claim"),
            &json!({"expected_revision": "5", "session_id": worker.session}),
            conflict,
            "scheduling_held",
        )
        .await;
    }

    async fn reopen(&self, worker: &Worker, peer: &Worker) {
        let conflict = StatusCode::CONFLICT;
        let done = self.done("Reopened").await;
        let after = [done.as_str()];
        let ready = self.task("Ready").await;
        self.needs(&ready, 1, &after).await;
        assert_eq!(self.state(&ready).await, ("todo".to_owned(), 2));
        let behind = self.task("Behind the ready one").await;
        self.needs(&behind, 1, &[&ready]).await;
        assert_eq!(
            self.state(&behind).await,
            ("waiting_dependency".to_owned(), 2)
        );

        let claimed = self.attempt(worker, "Claimed").await;
        self.needs(&claimed.task, 2, &after).await;
        let blocked = self.attempt(peer, "Blocked").await;
        self.needs(&blocked.task, 2, &after).await;
        let (status, value) = self
            .post(
                Some(&peer.token),
                &format!("/tasks/{}/block", blocked.task),
                &json!({
                    "ownership": blocked.ownership,
                    "expected_revision": "3",
                    "reason": "Waiting",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let overdue = self.attempt(worker, "Overdue").await;
        self.needs(&overdue.task, 2, &after).await;
        let (working, _) = self.produced("Working").await;
        self.needs(&working.task, 4, &after).await;
        assert_eq!(self.state(&working.task).await, ("working".to_owned(), 5));
        // Finished before, so its history is not rewritten.
        let finished = self.done("Finished").await;
        self.link(&finished, &done).await;
        let unrelated = self.attempt(worker, "Unrelated").await;

        let path = format!("/tasks/{done}/reopen");
        self.refused(None, &path, &ruling(4), conflict, "revision_conflict")
            .await;
        for task in [&ready, &claimed.task] {
            self.refused(
                None,
                &format!("/tasks/{task}/reopen"),
                &ruling(self.state(task).await.1),
                conflict,
                "invalid_transition",
            )
            .await;
        }
        let (key, reopened) = self
            .after_deadline(&overdue.task, self.decide(&done, "reopen", 5))
            .await;
        assert_eq!(reopened["status"], "todo");
        assert_eq!(reopened["revision"], "6");
        assert!(reopened.get("result_id").is_none(), "nothing is current");
        assert_eq!(
            self.audited(key, &done).await,
            [("tasks.approve".to_owned(), 6, Some("Decided".to_owned()))]
        );
        assert_eq!(
            self.facts(key, &done).await,
            [("task.changed".to_owned(), 6)]
        );

        assert_eq!(
            self.state(&ready).await,
            ("waiting_dependency".to_owned(), 3)
        );
        assert_eq!(
            self.facts(key, &ready).await,
            [("task.changed".to_owned(), 3)]
        );
        for (task, revision, lease, cause) in [
            (&claimed.task, 4, "revoked", "revoked"),
            (&blocked.task, 5, "revoked", "revoked"),
            (&working.task, 6, "revoked", "revoked"),
            (&overdue.task, 4, "expired", "lease_expired"),
        ] {
            assert_eq!(
                self.state(task).await,
                ("worker_lost".to_owned(), revision),
                "{task}"
            );
            assert_eq!(self.ended(task).await.0, lease);
            let package = self.package(task).await;
            assert_eq!(
                (package.0.as_str(), package.1.as_str()),
                ("blocked", cause),
                "recovery is captured and left to do"
            );
            assert_eq!(self.recovery_jobs(task).await, ["ready"]);
            assert_eq!(
                self.facts(key, task).await,
                [("task.worker_lost".to_owned(), revision)]
            );
        }
        for task in [&ready, &claimed.task, &overdue.task] {
            let audited = self.audited(key, task).await;
            assert_eq!(audited.len(), 1);
            assert_eq!(audited[0].1, self.state(task).await.1);
            assert_eq!(audited[0].2.as_deref(), Some("predecessor_reopened"));
        }
        assert_eq!(
            self.state(&behind).await,
            ("waiting_dependency".to_owned(), 2)
        );
        assert_eq!(self.state(&finished).await, ("done".to_owned(), 5));
        assert_eq!(self.state(&unrelated.task).await, ("claimed".to_owned(), 2));
        self.refused(
            Some(&worker.token),
            &format!("/tasks/{}/fail", claimed.task),
            &json!({"ownership": claimed.ownership, "expected_revision": "4", "reason": "Late"}),
            conflict,
            "stale_fence",
        )
        .await;
        let again = self
            .call(None, reqwest::Method::POST, &path, key, &ruling(5))
            .await;
        assert_eq!(again, (StatusCode::OK, true, reopened));
        assert_eq!(self.state(&ready).await.1, 3, "a replay walks nowhere");

        // The next execution is a claim with a generation of its own.
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{done}/claim"),
                &json!({"expected_revision": "6", "session_id": worker.session}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["lease"]["generation"], "2");

        // Its own predecessor decides where a reopened task goes.
        let waiting = self.task("Waiting again").await;
        self.needs(&waiting, 1, &[&behind]).await;
        self.decide(&waiting, "cancel", 2).await;
        let (_, reopened) = self.decide(&waiting, "reopen", 3).await;
        assert_eq!(reopened["status"], "waiting_dependency");
    }

    /// An edge that the API would not add any more, because the task is terminal.
    async fn link(&self, task: &str, predecessor: &str) {
        sqlx::query(
            "INSERT INTO aw.task_dependencies (workspace_id, task_id, predecessor_task_id,
                 added_by_principal_id, created_at)
             SELECT workspace_id, $2, $3, created_by_principal_id, clock_timestamp()
             FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(task).unwrap())
        .bind(Uuid::parse_str(predecessor).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
    }

    /// A request about one result, for `/reviews` or `/complete`.
    async fn about(&self, task: &str, result: &Value) -> Value {
        json!({
            "expected_revision": self.state(task).await.1.to_string(),
            "result_id": result,
            "context_version": self.own_context(task).await,
        })
    }

    async fn review(&self, task: &str, result: &Value) -> String {
        let body = self.about(task, result).await;
        self.created(&format!("/tasks/{task}/reviews"), &body).await["review_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn approve(&self, reviewer: &Worker, task: &str, review: &str, result: &Value) -> Value {
        let (status, value) = self
            .post(
                Some(&reviewer.token),
                &format!("/tasks/{task}/reviews/{review}/submit"),
                &json!({
                    "expected_revision": "1",
                    "expected_task_revision": self.state(task).await.1.to_string(),
                    "result_id": result,
                    "verdict": "approved",
                    "findings": "Looks right",
                    "evidence": [],
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value
    }

    /// What was approved before a reopening cannot complete the task after it.
    async fn reopen_reviewed(&self) {
        let scopes = [
            "workspace.read",
            "agents.session",
            "tasks.read",
            "tasks.review",
        ];
        let reviewer = self.worker("Reviews", &scopes, false).await;
        self.created(
            &format!("/projects/{}/grants", self.project),
            &json!({
                "principal_id": reviewer.principal,
                "authority": {"scopes": &scopes[2..]},
                "reason": "Authorize the review fixture",
            }),
        )
        .await;
        let created = self
            .created(
                "/tasks",
                &json!({
                    "project_id": self.project,
                    "title": "Reviewed and reopened",
                    "description": "Owned transition fixture.",
                    "priority": 0,
                    "acceptance_criteria": ["the reviewer agrees"],
                    "review_policy": {
                        "require_review": true,
                        "allowed_reviewer_kinds": ["human", "agent"],
                        "required_check_ids": [],
                        "critical": false,
                    },
                }),
            )
            .await;
        let task = created["task_id"].as_str().unwrap();
        let complete = format!("/tasks/{task}/complete");
        let reviews = format!("/tasks/{task}/reviews");
        let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
        let conflict = StatusCode::CONFLICT;

        let (_, old) = self.produce(task.to_owned(), 1).await;
        let approved = self.review(task, &old).await;
        let open = self.review(task, &old).await;
        self.approve(&reviewer, task, &approved, &old).await;
        let body = self.about(task, &old).await;
        let (status, value) = self.post(None, &complete, &body).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(self.state(task).await, ("done".to_owned(), 6));

        let (_, reopened) = self.decide(task, "reopen", 6).await;
        assert!(reopened.get("result_id").is_none());
        let body = self.about(task, &old).await;
        self.refused(None, &complete, &body, unprocessable, "invalid_reference")
            .await;

        // Neither before nor after the new attempt has a result of its own.
        let (status, claimed) = self
            .post(
                None,
                &format!("/tasks/{task}/claim"),
                &json!({"expected_revision": "7"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        let mut body = json!({
            "ownership": {
                "attempt_id": claimed["lease"]["attempt_id"],
                "lease_id": claimed["lease"]["lease_id"],
                "generation": claimed["lease"]["generation"],
            },
            "expected_revision": "8",
            "context_version": self.own_context(task).await,
        });
        let (status, value) = self
            .post(None, &format!("/tasks/{task}/start"), &body)
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let stale = self.about(task, &old).await;
        for path in [&complete, &reviews] {
            self.refused(None, path, &stale, unprocessable, "invalid_reference")
                .await;
        }
        body["expected_revision"] = json!("9");
        body["context_version"] = json!(self.own_context(task).await);
        body["summary"] = json!("Finished again");
        let new = self.created(&format!("/tasks/{task}/results"), &body).await["result_id"].clone();
        assert_ne!(new, old);
        let stale = self.about(task, &old).await;
        for path in [&complete, &reviews] {
            self.refused(None, path, &stale, unprocessable, "invalid_reference")
                .await;
        }
        let fresh = self.about(task, &new).await;
        self.refused(None, &complete, &fresh, conflict, "review_required")
            .await;

        // The request left open by the first attempt is about the old result only, also
        // once the task is in review again.
        let requested = self.review(task, &new).await;
        let late = self.approve(&reviewer, task, &open, &old).await;
        assert_eq!(late["validity"], "obsolete");
        let fresh = self.about(task, &new).await;
        self.refused(None, &complete, &fresh, conflict, "review_required")
            .await;

        self.approve(&reviewer, task, &requested, &new).await;
        let fresh = self.about(task, &new).await;
        let (status, value) = self.post(None, &complete, &fresh).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["result_id"], new);
        assert_eq!(self.state(task).await, ("done".to_owned(), 12));
        let stored: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM aw.task_results r WHERE r.task_id = $1),
                 (SELECT count(*) FROM aw.reviews v WHERE v.task_id = $1 AND v.verdict = 'approved')",
        )
        .bind(Uuid::parse_str(task).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(stored, (2, 3), "history is kept");
    }

    async fn reopen_many(&self) {
        let done = self.done("Needed by many").await;
        // More than two batches of the walk, and not a multiple of one.
        sqlx::query(
            "WITH dependents AS (
                 INSERT INTO aw.tasks (workspace_id, task_id, project_id, created_by_principal_id,
                     title, description, state, created_at, updated_at)
                 SELECT workspace_id, gen_random_uuid(), project_id, created_by_principal_id,
                     'One of many', 'Fixture.', 'todo', clock_timestamp(), clock_timestamp()
                 FROM aw.tasks, generate_series(1, 230)
                 WHERE workspace_id = $1 AND task_id = $2
                 RETURNING workspace_id, task_id, created_by_principal_id)
             INSERT INTO aw.task_dependencies (workspace_id, task_id, predecessor_task_id,
                 added_by_principal_id, created_at)
             SELECT workspace_id, task_id, $2, created_by_principal_id, clock_timestamp()
             FROM dependents",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&done).unwrap())
        .execute(self.admin)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        let (key, _) = self.decide(&done, "reopen", 5).await;
        let dependents: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT t.state, t.revision::bigint, count(*) FROM aw.tasks t
             JOIN aw.task_dependencies d USING (workspace_id, task_id)
             WHERE t.workspace_id = $1 AND d.predecessor_task_id = $2 GROUP BY 1, 2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&done).unwrap())
        .fetch_all(self.admin)
        .await
        .unwrap();
        assert_eq!(dependents, [("waiting_dependency".to_owned(), 2, 230)]);
        assert_eq!(self.events(key).await.len(), 231);
    }

    async fn archive(&self, worker: &Worker) {
        let conflict = StatusCode::CONFLICT;
        let done = self.done("Archived").await;
        let dependent = self.task("Needs the archived one").await;
        self.needs(&dependent, 1, &[&done]).await;
        let path = format!("/tasks/{done}/archive");
        self.refused(None, &path, &ruling(4), conflict, "revision_conflict")
            .await;
        self.refused(
            None,
            &format!("/tasks/{dependent}/archive"),
            &ruling(2),
            conflict,
            "invalid_transition",
        )
        .await;
        let (key, archived) = self.decide(&done, "archive", 5).await;
        assert_eq!(archived["status"], "done");
        assert_eq!(archived["revision"], "6");
        assert_eq!(archived["archived_at"], archived["updated_at"]);
        assert_eq!(self.events(key).await, ["task.changed"]);
        assert_eq!(
            self.audited(key, &done).await,
            [("tasks.archive".to_owned(), 6, Some("Decided".to_owned()))]
        );
        let marked: bool = sqlx::query_scalar(
            "SELECT t.archived_at = o.archived_at FROM aw.tasks t
             JOIN aw.workspace_objects o ON o.workspace_id = t.workspace_id
               AND o.object_type = 'task' AND o.object_id = t.task_id
             WHERE t.workspace_id = $1 AND t.task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&done).unwrap())
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(marked);
        let post = reqwest::Method::POST;
        let again = self.call(None, post, &path, key, &ruling(5)).await;
        assert_eq!(again, (StatusCode::OK, true, archived.clone()));
        let (status, _, read) = self
            .call(
                None,
                reqwest::Method::GET,
                &format!("/tasks/{done}"),
                Uuid::new_v4(),
                &Value::Null,
            )
            .await;
        assert_eq!((status, read), (StatusCode::OK, archived));
        for verb in ["archive", "reopen", "cancel"] {
            self.refused(
                None,
                &format!("/tasks/{done}/{verb}"),
                &ruling(6),
                StatusCode::NOT_FOUND,
                "not_found",
            )
            .await;
        }
        // It still counts as done for whoever depends on it.
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{dependent}/claim"),
                &json!({"expected_revision": "2", "session_id": worker.session}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");

        let attempt = self.attempt(worker, "Failed and archived").await;
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{}/fail", attempt.task),
                &json!({
                    "ownership": attempt.ownership,
                    "expected_revision": "2",
                    "reason": "No way",
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        for verb in ["cancel", "reopen"] {
            self.refused(
                None,
                &format!("/tasks/{}/{verb}", attempt.task),
                &ruling(3),
                conflict,
                "invalid_transition",
            )
            .await;
        }
        self.decide(&attempt.task, "archive", 3).await;
        assert_eq!(self.state(&attempt.task).await, ("failed".to_owned(), 4));
        assert_eq!(self.package(&attempt.task).await.0, "closed");
        assert_eq!(self.recovery_jobs(&attempt.task).await, ["cancelled"]);
    }

    async fn decision_access(&self, worker: &Worker) {
        let scopes = [
            "workspace.read",
            "agents.session",
            "tasks.read",
            "tasks.claim",
            "tasks.cancel",
            "tasks.approve",
            "tasks.archive",
        ];
        let outsider = self.worker("Decides elsewhere", &scopes, false).await;
        let agent = self.worker("Decides here", &scopes, false).await;
        self.created(
            &format!("/projects/{}/grants", self.project),
            &json!({
                "principal_id": agent.principal,
                "authority": {"scopes": &scopes[2..]},
                "reason": "Authorize the decision fixture",
            }),
        )
        .await;
        let open = self.task("Open to decisions").await;
        let closed = self.task("Closed by a decision").await;
        self.decide(&closed, "cancel", 1).await;
        let absent = Uuid::new_v4().to_string();
        let denied = StatusCode::FORBIDDEN;
        for (verb, task, revision) in [
            ("cancel", &open, 1),
            ("reopen", &closed, 2),
            ("archive", &closed, 2),
        ] {
            let mut answers = Vec::new();
            for target in [task, &absent] {
                let path = format!("/tasks/{target}/{verb}");
                let (status, mut value) = self
                    .post(Some(&outsider.token), &path, &ruling(revision))
                    .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{verb}: {value}");
                value["error"]["request_id"] = Value::Null;
                answers.push(value);
            }
            assert_eq!(answers[0], answers[1], "{verb} discloses a hidden task");
            let path = format!("/tasks/{task}/{verb}");
            // The grant of a worker does not cover the decision, which conceals the task.
            let body = ruling(revision);
            self.refused(
                Some(&worker.token),
                &path,
                &body,
                StatusCode::NOT_FOUND,
                "not_found",
            )
            .await;
            if verb != "archive" {
                // Not even with the scope: these two are for a person.
                self.refused(
                    Some(&agent.token),
                    &path,
                    &body,
                    denied,
                    "permission_denied",
                )
                .await;
            }
        }
        assert_eq!(self.state(&open).await, ("todo".to_owned(), 1));
        assert_eq!(self.state(&closed).await, ("cancelled".to_owned(), 2));
        // Archiving can be delegated.
        let (status, value) = self
            .post(
                Some(&agent.token),
                &format!("/tasks/{closed}/archive"),
                &ruling(2),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
    }

    async fn decision_races(&self, worker: &Worker) {
        let bearer = Some(worker.token.as_str());
        let post = reqwest::Method::POST;
        let ok = StatusCode::OK;
        let claiming = |revision: i64| json!({"expected_revision": revision.to_string(), "session_id": worker.session});
        for round in 0..6 {
            // Cancel against claim at one revision: exactly one of them happens.
            let task = self.task(&format!("Cancel or claim {round}")).await;
            let (cancel, claim) = (
                format!("/tasks/{task}/cancel"),
                format!("/tasks/{task}/claim"),
            );
            let (first, second) = (ruling(1), claiming(1));
            let (cancelled, claimed) = tokio::join!(
                self.post(None, &cancel, &first),
                self.post(bearer, &claim, &second)
            );
            let (loser, code, standing) = if cancelled.0 == ok {
                (&claimed, "invalid_transition", ("cancelled", 2, 0))
            } else {
                assert_eq!(claimed.0, ok, "{claimed:?} {cancelled:?}");
                (&cancelled, "revision_conflict", ("claimed", 2, 1))
            };
            assert_eq!(loser.0, StatusCode::CONFLICT, "{loser:?}");
            assert_eq!(loser.1["error"]["code"], code);
            let now = self.standing(&task).await;
            assert_eq!((now.0.as_str(), now.1, now.3), standing);

            // Cancel against release: one of them ends the lease, once.
            let attempt = self
                .attempt(worker, &format!("Cancel or release {round}"))
                .await;
            let task = attempt.task.as_str();
            let cancel = format!("/tasks/{task}/cancel");
            let release = format!(
                "/tasks/{task}/leases/{}/release",
                attempt.ownership["lease_id"].as_str().unwrap()
            );
            let first = ruling(2);
            let second = json!({
                "ownership": attempt.ownership,
                "expected_revision": "2",
                "reason": "Raced",
            });
            let (cancelled, released) = tokio::join!(
                self.post(None, &cancel, &first),
                self.post(bearer, &release, &second)
            );
            let (loser, code, state, lease) = if cancelled.0 == ok {
                (&released, "stale_fence", "cancelled", "revoked")
            } else {
                assert_eq!(released.0, ok, "{released:?} {cancelled:?}");
                (&cancelled, "revision_conflict", "worker_lost", "released")
            };
            assert_eq!(loser.0, StatusCode::CONFLICT, "{loser:?}");
            assert_eq!(loser.1["error"]["code"], code);
            assert_eq!(self.state(task).await, (state.to_owned(), 3));
            assert_eq!(self.ended(task).await.0, lease);

            // Reopening against a claim of a dependent: nobody works on it afterwards.
            let done = self.done(&format!("Reopened in a race {round}")).await;
            let dependent = self.task(&format!("Dependent {round}")).await;
            self.needs(&dependent, 1, &[&done]).await;
            let reopen = format!("/tasks/{done}/reopen");
            let claim = format!("/tasks/{dependent}/claim");
            let (first, second) = (ruling(5), claiming(2));
            let (reopened, claimed) = tokio::join!(
                self.post(None, &reopen, &first),
                self.post(bearer, &claim, &second)
            );
            assert_eq!(reopened.0, ok, "{reopened:?}");
            let (state, revision) = if claimed.0 == ok {
                ("worker_lost", 4)
            } else {
                assert_eq!(claimed.1["error"]["code"], "dependency_incomplete");
                ("waiting_dependency", 3)
            };
            assert_eq!(
                self.standing(&dependent).await,
                (state.to_owned(), revision, 0, 0)
            );

            // One key sent twice at once cancels once.
            let task = self.task(&format!("Cancelled twice {round}")).await;
            let cancel = format!("/tasks/{task}/cancel");
            let (key, body) = (Uuid::new_v4(), ruling(1));
            let (one, two) = tokio::join!(
                self.call(None, post.clone(), &cancel, key, &body),
                self.call(None, post.clone(), &cancel, key, &body)
            );
            assert_eq!((one.0, two.0), (ok, ok));
            assert_ne!(one.1, two.1, "one of them is the replay");
            assert_eq!(one.2, two.2);
            assert_eq!(self.state(&task).await, ("cancelled".to_owned(), 2));
        }
    }

    async fn update_and_retry(&self, worker: &Worker) {
        self.update_task_flows(worker).await;
        self.retry_task_flows(worker).await;
    }

    async fn update_task_flows(&self, worker: &Worker) {
        let patch = reqwest::Method::PATCH;
        let ok = StatusCode::OK;
        let conflict = StatusCode::CONFLICT;
        let bad = StatusCode::BAD_REQUEST;

        let parent = self.task("Parent task").await;
        let task = self.task("Editable task").await;
        let path = format!("/tasks/{task}");

        // Unauthenticated PATCH returns 401 authentication_required.
        let unauth = self
            .hub
            .client
            .patch(format!(
                "{}/v1/workspaces/{}{path}",
                self.hub.base, self.workspace
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({"expected_revision": "1", "title": "Nope"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let unauth_body: Value = unauth.json().await.unwrap();
        assert_eq!(unauth_body["error"]["code"], "authentication_required");

        // Invalid payloads return 400 invalid_request.
        for bad_body in [
            json!({"expected_revision": "1", "unknown_field": true}),
            json!({"expected_revision": "1", "title": ""}),
            json!({"expected_revision": "1", "priority": 101}),
            json!({"expected_revision": "1", "required_capabilities": ["rust", "rust"]}),
        ] {
            let (status, _, value) = self
                .call(None, patch.clone(), &path, Uuid::new_v4(), &bad_body)
                .await;
            assert_eq!(status, bad, "{bad_body}: {value}");
            assert_eq!(value["error"]["code"], "invalid_request");
        }

        // Non-empty required_capabilities is rejected with 422 capability_unavailable
        // and leaves the task revision unchanged.
        let (status, _, unsupported_caps) = self
            .call(
                None,
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &json!({"expected_revision": "1", "required_capabilities": ["rust"]}),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{unsupported_caps}"
        );
        assert_eq!(unsupported_caps["error"]["code"], "capability_unavailable");
        assert_eq!(self.standing(&task).await.1, 1);

        // Happy path: edit metadata, policy, and set parent_task_id.
        let edit_key = Uuid::new_v4();
        let edit_body = json!({
            "expected_revision": "1",
            "title": "Edited title",
            "description": "Updated description",
            "priority": 42,
            "acceptance_criteria": ["one", "two"],
            "parent_task_id": parent,
            "review_policy": {
                "require_review": true,
                "allowed_reviewer_kinds": ["human"],
                "required_check_ids": ["ci.unit"],
                "critical": true
            }
        });
        let (status, replay, updated) = self
            .call(None, patch.clone(), &path, edit_key, &edit_body)
            .await;
        assert_eq!((status, replay), (ok, false), "{updated}");
        assert_eq!(updated["revision"], "2");
        assert_eq!(updated["title"], "Edited title");
        assert_eq!(updated["description"], "Updated description");
        assert_eq!(updated["priority"], 42);
        assert_eq!(updated["acceptance_criteria"], json!(["one", "two"]));
        assert_eq!(updated["parent_task_id"], parent);
        assert_eq!(updated["review_policy"]["require_review"], true);
        assert_eq!(self.events(edit_key).await, ["task.changed"]);
        assert_eq!(
            self.audited(edit_key, &task).await,
            [("tasks.update".to_owned(), 2, None)]
        );

        // Exact idempotent replay returns 200 + Idempotent-Replay: true.
        let (status, replay, replayed) = self
            .call(None, patch.clone(), &path, edit_key, &edit_body)
            .await;
        assert_eq!((status, replay, replayed), (ok, true, updated));

        // Key collision with different body returns 409 idempotency_conflict.
        let (status, _, collided) = self
            .call(
                None,
                patch.clone(),
                &path,
                edit_key,
                &json!({"expected_revision": "1", "title": "Different"}),
            )
            .await;
        assert_eq!(status, conflict, "{collided}");
        assert_eq!(collided["error"]["code"], "idempotency_conflict");

        // Stale revision returns 409 revision_conflict.
        let (status, _, stale) = self
            .call(
                None,
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &json!({"expected_revision": "1", "title": "Stale"}),
            )
            .await;
        assert_eq!(status, conflict, "{stale}");
        assert_eq!(stale["error"]["code"], "revision_conflict");

        // Parent cycle (self and 2-node) returns 409 dependency_cycle.
        let (status, _, self_cycle) = self
            .call(
                None,
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &json!({"expected_revision": "2", "parent_task_id": task}),
            )
            .await;
        assert_eq!(status, conflict, "{self_cycle}");
        assert_eq!(self_cycle["error"]["code"], "dependency_cycle");

        let (status, _, two_cycle) = self
            .call(
                None,
                patch.clone(),
                &format!("/tasks/{parent}"),
                Uuid::new_v4(),
                &json!({"expected_revision": "1", "parent_task_id": task}),
            )
            .await;
        assert_eq!(status, conflict, "{two_cycle}");
        assert_eq!(two_cycle["error"]["code"], "dependency_cycle");

        // Clearing parent_task_id with null works and increments revision.
        let (status, _, cleared) = self
            .call(
                None,
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &json!({"expected_revision": "2", "parent_task_id": Value::Null}),
            )
            .await;
        assert_eq!(status, ok, "{cleared}");
        assert_eq!(cleared["revision"], "3");
        assert!(cleared.get("parent_task_id").is_none());

        // Access control: outsider -> 404, project-granted agent without tasks.update scope -> 403, missing -> 404.
        let outsider = self
            .worker(
                "Edit outsider",
                &["workspace.read", "agents.session", "tasks.update"],
                false,
            )
            .await;
        let reader = self
            .worker(
                "Edit reader",
                &["workspace.read", "agents.session", "tasks.read"],
                false,
            )
            .await;
        self.created(
            &format!("/projects/{}/grants", self.project),
            &json!({
                "principal_id": reader.principal,
                "authority": {"scopes": ["tasks.read", "tasks.update"]},
                "reason": "Grant update visibility so bearer ceiling triggers 403 on updateTask",
            }),
        )
        .await;
        let probe = json!({"expected_revision": "3", "title": "Blocked"});
        let (status, _, val) = self
            .call(
                Some(&outsider.token),
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &probe,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{val}");
        assert_eq!(val["error"]["code"], "not_found");

        let (status, _, val) = self
            .call(
                Some(&reader.token),
                patch.clone(),
                &path,
                Uuid::new_v4(),
                &probe,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{val}");
        assert_eq!(val["error"]["code"], "permission_denied");

        let (status, _, val) = self
            .call(
                None,
                patch.clone(),
                &format!("/tasks/{}", Uuid::new_v4()),
                Uuid::new_v4(),
                &probe,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{val}");
        assert_eq!(val["error"]["code"], "not_found");

        // Optional ownership fence requires the claiming agent's session to still be open.
        let owned = self.attempt(worker, "Owned editable task").await;
        let owned_path = format!("/tasks/{}", owned.task);
        sqlx::query(
            "UPDATE aw.agent_sessions SET ended_at = clock_timestamp(), end_reason = 'closed'
             WHERE workspace_id = $1 AND session_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&worker.session).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        let (status, _, closed_session) = self
            .call(
                Some(&worker.token),
                patch.clone(),
                &owned_path,
                Uuid::new_v4(),
                &json!({
                    "expected_revision": owned.revision.to_string(),
                    "ownership": owned.ownership,
                    "title": "Edited after session closed",
                }),
            )
            .await;
        assert_eq!(status, conflict, "{closed_session}");
        assert_eq!(closed_session["error"]["code"], "stale_fence");
        assert_eq!(self.standing(&owned.task).await.1, owned.revision);
        sqlx::query(
            "UPDATE aw.agent_sessions SET ended_at = NULL, end_reason = NULL
             WHERE workspace_id = $1 AND session_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&worker.session).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        let (status, _, reopened_edit) = self
            .call(
                Some(&worker.token),
                patch,
                &owned_path,
                Uuid::new_v4(),
                &json!({
                    "expected_revision": owned.revision.to_string(),
                    "ownership": owned.ownership,
                    "title": "Edited with open session",
                }),
            )
            .await;
        assert_eq!(status, ok, "{reopened_edit}");
        assert_eq!(reopened_edit["revision"], (owned.revision + 1).to_string());
    }

    async fn retry_task_flows(&self, worker: &Worker) {
        let post = reqwest::Method::POST;
        let ok = StatusCode::OK;
        let conflict = StatusCode::CONFLICT;

        // Fail an owned attempt so the task enters `failed` (revision 3).
        let attempt = self.attempt(worker, "Retryable failed task").await;
        let task = attempt.task.clone();
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{task}/fail"),
                &json!({
                    "ownership": attempt.ownership,
                    "expected_revision": "2",
                    "reason": "Transient failure",
                }),
            )
            .await;
        assert_eq!(status, ok, "{value}");
        assert_eq!(value["status"], "failed");
        assert_eq!(value["revision"], "3");

        let retry_path = format!("/tasks/{task}/retry");

        // Unauthenticated POST returns 401 authentication_required.
        let unauth = self
            .hub
            .client
            .post(format!(
                "{}/v1/workspaces/{}{retry_path}",
                self.hub.base, self.workspace
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&ruling(3))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let unauth_body: Value = unauth.json().await.unwrap();
        assert_eq!(unauth_body["error"]["code"], "authentication_required");

        // Revision conflict returns 409 revision_conflict.
        self.refused(None, &retry_path, &ruling(2), conflict, "revision_conflict")
            .await;

        // Invalid transitions from todo, done, cancelled return 409 invalid_transition.
        let todo = self.task("Cannot retry todo").await;
        self.refused(
            None,
            &format!("/tasks/{todo}/retry"),
            &ruling(1),
            conflict,
            "invalid_transition",
        )
        .await;
        let done = self.done("Cannot retry done").await;
        self.refused(
            None,
            &format!("/tasks/{done}/retry"),
            &ruling(5),
            conflict,
            "invalid_transition",
        )
        .await;
        let cancelled = self.task("Cannot retry cancelled").await;
        self.decide(&cancelled, "cancel", 1).await;
        self.refused(
            None,
            &format!("/tasks/{cancelled}/retry"),
            &ruling(2),
            conflict,
            "invalid_transition",
        )
        .await;

        // Happy path: failed -> todo, closes recovery package & jobs, emits task.changed.
        let retry_key = Uuid::new_v4();
        let retry_body = json!({"expected_revision": "3", "reason": "Retry after fix"});
        let (status, replay, retried) = self
            .call(None, post.clone(), &retry_path, retry_key, &retry_body)
            .await;
        assert_eq!((status, replay), (ok, false), "{retried}");
        assert_eq!(retried["status"], "todo");
        assert_eq!(retried["revision"], "4");
        assert!(retried.get("result_id").is_none());
        assert_eq!(self.package(&task).await.0, "closed");
        assert_eq!(self.recovery_jobs(&task).await, ["cancelled"]);
        assert!(
            self.events(retry_key)
                .await
                .contains(&"task.changed".to_owned())
        );
        assert_eq!(
            self.audited(retry_key, &task).await,
            [(
                "tasks.assign".to_owned(),
                4,
                Some("Retry after fix".to_owned())
            )]
        );

        // Exact replay returns 200 + Idempotent-Replay: true; collision returns 409.
        let (status, replay, replayed) = self
            .call(None, post.clone(), &retry_path, retry_key, &retry_body)
            .await;
        assert_eq!((status, replay, replayed), (ok, true, retried));
        let (status, _, collided) = self
            .call(
                None,
                post.clone(),
                &retry_path,
                retry_key,
                &json!({"expected_revision": "3", "reason": "Other reason"}),
            )
            .await;
        assert_eq!(status, conflict, "{collided}");
        assert_eq!(collided["error"]["code"], "idempotency_conflict");

        // Failed task with an incomplete predecessor transitions to `waiting_dependency`.
        let pred = self.task("Incomplete predecessor").await;
        let dep_attempt = self.attempt(worker, "Failed dependent").await;
        let dep_task = dep_attempt.task.clone();
        let (status, value) = self
            .post(
                Some(&worker.token),
                &format!("/tasks/{dep_task}/fail"),
                &json!({
                    "ownership": dep_attempt.ownership,
                    "expected_revision": "2",
                    "reason": "Failed before dep",
                }),
            )
            .await;
        assert_eq!(status, ok, "{value}");
        sqlx::query(
            "INSERT INTO aw.task_dependencies (
                workspace_id, task_id, predecessor_task_id, added_by_principal_id, created_at
             )
             SELECT workspace_id, $2, $3, created_by_principal_id, clock_timestamp()
             FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&dep_task).unwrap())
        .bind(Uuid::parse_str(&pred).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        let (status, waiting) = self
            .post(None, &format!("/tasks/{dep_task}/retry"), &ruling(3))
            .await;
        assert_eq!(status, ok, "{waiting}");
        assert_eq!(waiting["status"], "waiting_dependency");
        assert_eq!(waiting["revision"], "4");

        // worker_lost with blocked recovery returns 409 recovery_blocked; ready recovery succeeds.
        let lost_attempt = self.attempt(worker, "Lost task for retry").await;
        let lost_task = lost_attempt.task.clone();
        let release_path = format!(
            "/tasks/{lost_task}/leases/{}/release",
            lost_attempt.ownership["lease_id"].as_str().unwrap()
        );
        let (status, value) = self
            .post(
                Some(&worker.token),
                &release_path,
                &json!({
                    "ownership": lost_attempt.ownership,
                    "expected_revision": "2",
                    "reason": "Stopping",
                }),
            )
            .await;
        assert_eq!(status, ok, "{value}");
        assert_eq!(value["task"]["status"], "worker_lost");
        let lost_retry = format!("/tasks/{lost_task}/retry");
        self.refused(None, &lost_retry, &ruling(3), conflict, "recovery_blocked")
            .await;

        sqlx::query(
            "UPDATE aw.recovery_packages SET state = 'ready', revision = revision + 1
             WHERE workspace_id = $1 AND task_id = $2 AND state = 'blocked'",
        )
        .bind(self.id())
        .bind(Uuid::parse_str(&lost_task).unwrap())
        .execute(self.admin)
        .await
        .unwrap();
        let (status, recovered) = self.post(None, &lost_retry, &ruling(3)).await;
        assert_eq!(status, ok, "{recovered}");
        assert_eq!(recovered["status"], "todo");
        assert_eq!(recovered["revision"], "4");

        // Access control: project-granted agent without tasks.assign scope -> 403, missing -> 404.
        let reader = self
            .worker(
                "Retry reader",
                &["workspace.read", "agents.session", "tasks.read"],
                false,
            )
            .await;
        self.created(
            &format!("/projects/{}/grants", self.project),
            &json!({
                "principal_id": reader.principal,
                "authority": {"scopes": ["tasks.read", "tasks.assign"]},
                "reason": "Grant assign visibility so bearer ceiling triggers 403 on retryTask",
            }),
        )
        .await;
        self.refused(
            Some(&reader.token),
            &retry_path,
            &ruling(4),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        self.refused(
            None,
            &format!("/tasks/{}/retry", Uuid::new_v4()),
            &ruling(1),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
}

fn ruling(revision: i64) -> Value {
    json!({"expected_revision": revision.to_string(), "reason": "Decided"})
}
