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
}
