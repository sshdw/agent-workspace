//! Timeline, audit, and audit export over the real Hub HTTP and PostgreSQL paths.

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
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use tokio::time::timeout;
use uuid::Uuid;

const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const ORIGIN: &str = "https://hub.example.test";
const PASSWORD: &str = "fixture passphrase exact";
const BOOTSTRAP_SECRET: &str = "bootstrap-secret-fixture-value-ok";
const CSRF_KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

static DATABASE_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        let mut cmd = command(&["serve"]);
        cmd.env(RUNTIME_DSN, database)
            .env(LISTEN_ADDR, "127.0.0.1:0")
            .env("AW_HUB_BOOTSTRAP_SECRET_DIGEST", bootstrap_digest())
            .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
            .env("AW_HUB_CSRF_HMAC_KEY", CSRF_KEY)
            .env("AW_HUB_DEPLOYMENT_INCARNATION", INCARNATION);
        let mut child = RunningChild(Some(cmd.spawn().expect("start the product Hub binary")));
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
                .unwrap();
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

fn random_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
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

async fn database_fixture() -> (PgPool, reqwest::Url) {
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
        .unwrap();
    (admin, runtime_url)
}

async fn post_cookie(
    hub: &Hub,
    cookie: &str,
    csrf: &str,
    path: &str,
    body: Value,
) -> reqwest::Response {
    hub.client
        .post(format!("{}{path}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", cookie)
        .header("X-AW-CSRF", csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn get_cookie(hub: &Hub, cookie: &str, path: &str) -> reqwest::Response {
    hub.client
        .get(format!("{}{path}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Cookie", cookie)
        .send()
        .await
        .unwrap()
}

async fn get_bearer(hub: &Hub, token: &str, path: &str) -> reqwest::Response {
    hub.client
        .get(format!("{}{path}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap()
}

async fn invite_user(
    hub: &Hub,
    workspace: &str,
    owner_cookie: &str,
    owner_csrf: &str,
    email: &str,
    role: &str,
    name: &str,
) -> (String, String, String) {
    let invited = json_at(
        post_cookie(
            hub,
            owner_cookie,
            owner_csrf,
            &format!("/v1/workspaces/{workspace}/invitations"),
            json!({ "email": email, "role": role }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let accepted = hub
        .client
        .post(format!("{}/v1/auth/invitations/accept", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": invited["invite_secret"],
            "email": email,
            "password": PASSWORD,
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
    let principal_id = body["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (cookie, csrf, principal_id)
}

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
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T00:00:00Z")
}

fn target_ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["target"]["id"].as_str().map(str::to_owned))
        .collect()
}

async fn insert_target_row(
    admin: &PgPool,
    workspace: &str,
    actor: &str,
    target_type: &str,
    target_id: &str,
    project_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO aw.audit_records (
            workspace_id, audit_id, actor_principal_id, source_kind, correlation_id,
            project_id, target_type, target_id, action, result, metadata, occurred_at
         ) VALUES ($1, $2, $3, 'hub', $4, $5, $6, $7, 'workspace.read', 'succeeded', '{}'::jsonb, clock_timestamp())",
    )
    .bind(Uuid::parse_str(workspace).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(actor).unwrap())
    .bind(Uuid::new_v4())
    .bind(project_id.map(|id| Uuid::parse_str(id).unwrap()))
    .bind(target_type)
    .bind(Uuid::parse_str(target_id).unwrap())
    .execute(admin)
    .await
    .unwrap();
}

async fn assert_hidden_target(
    hub: &Hub,
    cookie: &str,
    workspace: &str,
    entity_id: &str,
    audit_ok: bool,
) {
    let timeline = json_at(
        get_cookie(
            hub,
            cookie,
            &format!("/v1/workspaces/{workspace}/timeline?limit=200"),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert!(
        !target_ids(&timeline).iter().any(|id| id == entity_id),
        "timeline leaked {entity_id}"
    );
    let filtered = json_at(
        get_cookie(
            hub,
            cookie,
            &format!("/v1/workspaces/{workspace}/timeline?entity_id={entity_id}"),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(filtered["items"], json!([]), "timeline filter {entity_id}");
    assert!(filtered["next_cursor"].is_null());
    if !audit_ok {
        return;
    }
    for path in [
        format!("/v1/workspaces/{workspace}/audit?limit=200"),
        format!("/v1/workspaces/{workspace}/audit/export?limit=200"),
    ] {
        let page = json_at(get_cookie(hub, cookie, &path).await, StatusCode::OK).await;
        assert!(
            !target_ids(&page).iter().any(|id| id == entity_id),
            "{path} leaked {entity_id}"
        );
    }
    for path in [
        format!("/v1/workspaces/{workspace}/audit?entity_id={entity_id}"),
        format!("/v1/workspaces/{workspace}/audit/export?entity_id={entity_id}"),
    ] {
        let page = json_at(get_cookie(hub, cookie, &path).await, StatusCode::OK).await;
        assert_eq!(page["items"], json!([]), "{path}");
        assert!(page["next_cursor"].is_null(), "{path}");
    }
}

fn bearer_digest(token_hex: &str) -> Vec<u8> {
    let raw: Vec<u8> = (0..token_hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&token_hex[index..index + 2], 16).unwrap())
        .collect();
    let mut sha = Sha256::new();
    sha.update(b"aw/bearer/v1\0");
    sha.update(&raw);
    sha.finalize().to_vec()
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn timeline_audit_export_enforce_denial_concealment_and_export_audit() {
    let _fixture = DATABASE_FIXTURE.lock().await;
    let (admin, runtime_url) = database_fixture().await;
    let hub = Hub::launch(runtime_url.as_str()).await;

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
            "workspace_name": "Audit WS"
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
    let owner_csrf = bootstrap["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_id = bootstrap["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (member_cookie, _, member_id) = invite_user(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "member@example.test",
        "member",
        "Member",
    )
    .await;
    let (viewer_cookie, _, _) = invite_user(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "viewer@example.test",
        "viewer",
        "Viewer",
    )
    .await;

    let agent = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/agents"),
            json!({ "display_name": "reader-bot" }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    let agent_cred = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/credentials"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": ["events.read", "workspace.read", "agents.read"] },
                "expires_at": credential_expiry()
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let agent_token = agent_cred["token"].as_str().unwrap().to_owned();
    let agent_token_id = agent_cred["credential"]["credential_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let service = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/service-principals"),
            json!({
                "name": "timeline-reader",
                "authority": { "scopes": ["events.read", "workspace.read"] }
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let service_id = service["principal_id"].as_str().unwrap().to_owned();
    let service_token = "11".repeat(32);
    sqlx::query(
        "INSERT INTO aw.api_tokens (
            workspace_id, api_token_id, principal_id, issued_by_principal_id,
            secret_hash, permission_ceiling, created_at, expires_at
         ) VALUES (
            $1, $2, $3, $4, $5, $6, clock_timestamp(),
            clock_timestamp() + interval '1 day'
         )",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&service_id).unwrap())
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .bind(bearer_digest(&service_token))
    .bind(json!({ "scopes": ["events.read", "workspace.read"] }))
    .execute(&admin)
    .await
    .unwrap();

    let timeline = format!("/v1/workspaces/{workspace}/timeline?limit=200");
    let audit = format!("/v1/workspaces/{workspace}/audit?limit=200");
    let export = format!("/v1/workspaces/{workspace}/audit/export?limit=200");

    json_at(
        get_cookie(&hub, &member_cookie, &timeline).await,
        StatusCode::OK,
    )
    .await;
    json_at(
        get_bearer(&hub, &service_token, &timeline).await,
        StatusCode::OK,
    )
    .await;
    for (label, response) in [
        (
            "member audit",
            get_cookie(&hub, &member_cookie, &audit).await,
        ),
        (
            "member export",
            get_cookie(&hub, &member_cookie, &export).await,
        ),
        (
            "viewer audit",
            get_cookie(&hub, &viewer_cookie, &audit).await,
        ),
        (
            "viewer export",
            get_cookie(&hub, &viewer_cookie, &export).await,
        ),
        ("agent audit", get_bearer(&hub, &agent_token, &audit).await),
        (
            "agent export",
            get_bearer(&hub, &agent_token, &export).await,
        ),
        (
            "service audit",
            get_bearer(&hub, &service_token, &audit).await,
        ),
        (
            "service export",
            get_bearer(&hub, &service_token, &export).await,
        ),
    ] {
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["error"]["code"], "permission_denied", "{label}");
        assert!(body.get("items").is_none(), "{label}");
    }

    let message = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/messages"),
            json!({
                "scope": { "kind": "direct", "recipient_ids": [member_id] },
                "kind": "text",
                "body": "private note"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let message_id = message["message_id"].as_str().unwrap().to_owned();
    let inbox = json_at(
        get_cookie(
            &hub,
            &member_cookie,
            &format!("/v1/workspaces/{workspace}/inbox"),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let inbox_id = inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["linked_entity"]["id"] == message_id)
        .unwrap()["inbox_item_id"]
        .as_str()
        .unwrap()
        .to_owned();

    sqlx::query(
        "INSERT INTO aw.audit_records (
            workspace_id, audit_id, actor_principal_id, source_kind, correlation_id,
            target_type, target_id, action, result, metadata, occurred_at
         ) VALUES
            ($1, $2, $3, 'hub', $4, 'inbox_item', $5, 'inbox.ack', 'succeeded', '{}'::jsonb, clock_timestamp()),
            ($1, $6, $3, 'hub', $7, 'workspace', $1, 'workspace.read', 'denied', '{}'::jsonb, clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&member_id).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&inbox_id).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .execute(&admin)
    .await
    .unwrap();

    let session_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.agent_sessions (
            workspace_id, session_id, agent_id, api_token_id, integration_mode,
            capability_manifest, created_at, last_seen_at
         ) VALUES ($1, $2, $3, $4, 'direct', '{}'::jsonb, clock_timestamp(), clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(session_id)
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .bind(Uuid::parse_str(&agent_token_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let session_id = session_id.to_string();
    sqlx::query(
        "INSERT INTO aw.audit_records (
            workspace_id, audit_id, actor_principal_id, session_id, source_kind, correlation_id,
            target_type, target_id, action, result, metadata, occurred_at
         ) VALUES ($1, $2, $3, $4, 'hub', $5, 'agent', $3, 'agents.session', 'succeeded', '{}'::jsonb, clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .bind(Uuid::parse_str(&session_id).unwrap())
    .bind(Uuid::new_v4())
    .execute(&admin)
    .await
    .unwrap();

    let member_timeline = json_at(
        get_cookie(&hub, &member_cookie, &timeline).await,
        StatusCode::OK,
    )
    .await;
    let viewer_timeline = json_at(
        get_cookie(&hub, &viewer_cookie, &timeline).await,
        StatusCode::OK,
    )
    .await;
    let owner_audit = json_at(
        get_cookie(&hub, &owner_cookie, &audit).await,
        StatusCode::OK,
    )
    .await;

    let member_targets = target_ids(&member_timeline);
    let viewer_targets = target_ids(&viewer_timeline);
    assert!(member_targets.iter().any(|id| id == &message_id));
    assert!(member_targets.iter().any(|id| id == &inbox_id));
    assert!(!viewer_targets.iter().any(|id| id == &message_id));
    assert!(!viewer_targets.iter().any(|id| id == &inbox_id));
    let denied: Vec<&Value> = viewer_timeline["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["result"] == "denied")
        .collect();
    let member_denied = member_timeline["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["result"] == "denied")
        .count();
    assert!(denied.is_empty(), "viewer denied={denied:?}");
    assert_eq!(member_denied, 0);
    let member_agent_row = member_timeline["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["actor"]["principal_id"] == agent_id)
        .expect("member timeline includes the agent session row");
    assert!(member_agent_row["actor"].get("session_id").is_none());
    assert!(member_agent_row["actor"].get("owner_id").is_none());
    let owner_agent_row = owner_audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["actor"]["principal_id"] == agent_id)
        .expect("owner audit includes the agent session row");
    assert_eq!(owner_agent_row["actor"]["session_id"], session_id);
    assert_eq!(owner_agent_row["actor"]["owner_id"], owner_id);
    assert!(
        owner_audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["result"] == "denied")
    );

    let restricted = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects"),
            json!({
                "name": "Secret",
                "visibility": "restricted",
                "review_policy": {}
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let restricted_id = restricted["project_id"].as_str().unwrap().to_owned();
    let auditor_home = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects"),
            json!({
                "name": "Auditor",
                "visibility": "restricted",
                "review_policy": {}
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let auditor_home_id = auditor_home["project_id"].as_str().unwrap().to_owned();
    json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects/{auditor_home_id}/grants"),
            json!({
                "principal_id": member_id,
                "authority": { "scopes": ["audit.read"] }
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects/{restricted_id}/grants"),
            json!({
                "principal_id": member_id,
                "authority": { "scopes": ["events.read"] }
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    sqlx::query(
        "INSERT INTO aw.audit_records (
            workspace_id, audit_id, actor_principal_id, source_kind, correlation_id,
            project_id, target_type, target_id, action, result, metadata, occurred_at
         ) VALUES ($1, $2, $3, 'hub', $4, $5, 'project', $5, 'projects.read', 'succeeded', '{}'::jsonb, clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .bind(Uuid::new_v4())
    .bind(Uuid::parse_str(&restricted_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let member_audit = json_at(
        get_cookie(&hub, &member_cookie, &audit).await,
        StatusCode::OK,
    )
    .await;
    assert!(
        member_audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["project_id"] != restricted_id),
        "events.read grant must not reveal restricted audit rows"
    );
    let hidden_project = json_at(
        get_cookie(
            &hub,
            &member_cookie,
            &format!("/v1/workspaces/{workspace}/audit?project_id={restricted_id}"),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(hidden_project["items"], json!([]));
    assert!(hidden_project["next_cursor"].is_null());

    for path in [
        format!("/v1/workspaces/{workspace}/timeline?entity_id={message_id}"),
        format!("/v1/workspaces/{workspace}/timeline?entity_id={inbox_id}"),
    ] {
        let page = json_at(
            get_cookie(&hub, &viewer_cookie, &path).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(page["items"], json!([]), "{path}");
        assert!(page["next_cursor"].is_null(), "{path}");
    }
    for path in [
        format!("/v1/workspaces/{workspace}/audit?entity_id={inbox_id}"),
        format!("/v1/workspaces/{workspace}/audit/export?entity_id={inbox_id}"),
    ] {
        let page = json_at(get_cookie(&hub, &owner_cookie, &path).await, StatusCode::OK).await;
        assert_eq!(page["items"], json!([]), "{path}");
        assert!(page["next_cursor"].is_null(), "{path}");
    }

    let project = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects"),
            json!({ "name": "Core", "review_policy": {} }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let project_id = project["project_id"].as_str().unwrap().to_owned();
    let task = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/tasks"),
            json!({
                "project_id": project_id,
                "title": "Scoped work",
                "description": "Visibility fixture",
                "priority": 0,
                "acceptance_criteria": ["stay hidden when scoped"]
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let task_id = task["task_id"].as_str().unwrap().to_owned();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "task",
        &task_id,
        Some(&project_id),
    )
    .await;
    let (owner_user, owner_session): (Uuid, Uuid) = sqlx::query_as(
        "SELECT p.user_id, s.web_session_id
         FROM aw.principals p
         JOIN aw.web_sessions s ON s.user_id = p.user_id
         WHERE p.workspace_id = $1 AND p.principal_id = $2
         ORDER BY s.created_at DESC LIMIT 1",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    let attempt_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.task_attempts (
            workspace_id, attempt_id, task_id, owner_principal_id, user_id, web_session_id,
            generation, started_at
         ) VALUES ($1, $2, $3, $4, $5, $6, 1, clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(attempt_id)
    .bind(Uuid::parse_str(&task_id).unwrap())
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .bind(owner_user)
    .bind(owner_session)
    .execute(&admin)
    .await
    .unwrap();
    let result_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.task_results (
            workspace_id, result_id, task_id, attempt_id, version,
            published_by_principal_id, summary, published_at
         ) VALUES ($1, $2, $3, $4, 1, $5, 'fixture', clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(result_id)
    .bind(Uuid::parse_str(&task_id).unwrap())
    .bind(attempt_id)
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let result_id = result_id.to_string();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "result",
        &result_id,
        Some(&project_id),
    )
    .await;
    sqlx::query(
        "UPDATE aw.tasks SET task_scope = '{\"restricted\":true}'::jsonb
         WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&task_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    assert_hidden_target(&hub, &viewer_cookie, &workspace, &task_id, false).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &task_id, true).await;
    assert_hidden_target(&hub, &owner_cookie, &workspace, &task_id, true).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &result_id, true).await;
    sqlx::query(
        "UPDATE aw.tasks SET task_scope = '{}'::jsonb, archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&task_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    assert_hidden_target(&hub, &member_cookie, &workspace, &result_id, true).await;
    assert_hidden_target(&hub, &owner_cookie, &workspace, &result_id, true).await;

    let visible_task = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/tasks"),
            json!({
                "project_id": project_id,
                "title": "Linked work",
                "description": "Message link fixture",
                "priority": 0,
                "acceptance_criteria": ["stay hidden when scoped"]
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let visible_task_id = visible_task["task_id"].as_str().unwrap().to_owned();
    let linked = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/messages"),
            json!({
                "scope": { "kind": "project", "project_id": project_id },
                "kind": "text",
                "body": "see linked task"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let linked_id = linked["message_id"].as_str().unwrap().to_owned();
    sqlx::query("INSERT INTO aw.message_links VALUES ($1, $2, 'task', $3)")
        .bind(Uuid::parse_str(&workspace).unwrap())
        .bind(Uuid::parse_str(&linked_id).unwrap())
        .bind(Uuid::parse_str(&visible_task_id).unwrap())
        .execute(&admin)
        .await
        .unwrap();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "message",
        &linked_id,
        Some(&project_id),
    )
    .await;
    sqlx::query(
        "UPDATE aw.tasks SET task_scope = '{\"restricted\":true}'::jsonb
         WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&visible_task_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    assert_hidden_target(&hub, &viewer_cookie, &workspace, &linked_id, false).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &linked_id, true).await;
    assert_hidden_target(&hub, &owner_cookie, &workspace, &linked_id, true).await;

    let private_pool = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.quota_pools (
            workspace_id, pool_id, owner_principal_id, provider, account_pseudonym,
            scope_key, metric, unit, window_kind, visibility, created_at
         ) VALUES ($1, $2, $3, 'fixture', 'acct', 'private-pool', 'tokens', 'count',
                   'rolling', 'private', clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(private_pool)
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let private_pool = private_pool.to_string();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "quota_pool",
        &private_pool,
        None,
    )
    .await;
    assert_hidden_target(&hub, &viewer_cookie, &workspace, &private_pool, false).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &private_pool, true).await;
    let retired_pool = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.quota_pools (
            workspace_id, pool_id, owner_principal_id, provider, account_pseudonym,
            scope_key, metric, unit, window_kind, visibility, created_at, retired_at
         ) VALUES ($1, $2, $3, 'fixture', 'acct', 'retired-pool', 'tokens', 'count',
                   'rolling', 'workspace_detail', clock_timestamp(), clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(retired_pool)
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let retired_pool = retired_pool.to_string();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "quota_pool",
        &retired_pool,
        None,
    )
    .await;
    assert_hidden_target(&hub, &owner_cookie, &workspace, &retired_pool, true).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &retired_pool, true).await;

    let folder_id = Uuid::new_v4();
    let artifact_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'vault')",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(folder_id)
    .bind(Uuid::parse_str(&project_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.artifacts (
            workspace_id, artifact_id, project_id, folder_id, created_by_principal_id, name, created_at
         ) VALUES ($1, $2, $3, $4, $5, 'secret.bin', clock_timestamp())",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(artifact_id)
    .bind(Uuid::parse_str(&project_id).unwrap())
    .bind(folder_id)
    .bind(Uuid::parse_str(&owner_id).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE aw.folders SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(folder_id)
    .execute(&admin)
    .await
    .unwrap();
    let artifact_id = artifact_id.to_string();
    insert_target_row(
        &admin,
        &workspace,
        &owner_id,
        "artifact",
        &artifact_id,
        Some(&project_id),
    )
    .await;
    assert_hidden_target(&hub, &viewer_cookie, &workspace, &artifact_id, false).await;
    assert_hidden_target(&hub, &member_cookie, &workspace, &artifact_id, true).await;
    assert_hidden_target(&hub, &owner_cookie, &workspace, &artifact_id, true).await;

    let export_response = get_cookie(&hub, &owner_cookie, &export).await;
    let request_id = export_response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let export_page = json_at(export_response, StatusCode::OK).await;
    assert!(
        export_page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["target"]["id"] != inbox_id)
    );
    assert!(
        owner_audit["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["target"]["id"] != inbox_id)
    );
    let stored: (String, String) = sqlx::query_as(
        "SELECT request_id::text, correlation_id::text FROM aw.audit_records
         WHERE workspace_id = $1 AND action = 'audit.export' AND result = 'succeeded'
         ORDER BY occurred_at DESC, audit_id DESC LIMIT 1",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(stored.0, request_id);
    assert_ne!(stored.0, stored.1);

    let before_fail: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1 AND action = 'audit.export'",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    let runtime_role = runtime_url.username().to_owned();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "REVOKE INSERT ON aw.audit_records FROM {runtime_role}"
    )))
    .execute(&admin)
    .await
    .unwrap();
    let failed = get_cookie(&hub, &owner_cookie, &export).await;
    let failed_status = failed.status();
    let failed_body = failed.text().await.unwrap();
    assert_eq!(
        failed_status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{failed_body}"
    );
    let failed_json: Value = serde_json::from_str(&failed_body).unwrap();
    assert!(failed_json.get("items").is_none());
    assert_eq!(failed_json["error"]["code"], "service_unavailable");
    let after_fail: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1 AND action = 'audit.export'",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(after_fail, before_fail);
}
