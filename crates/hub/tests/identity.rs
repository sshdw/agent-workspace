use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Once,
    time::Duration,
};

use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::time::timeout;

const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const IDENTITY_ADMIN_DSN: &str = "AW_IDENTITY_ADMIN_DATABASE_URL";
const ORIGIN: &str = "https://hub.example.test";
const BOOTSTRAP_SECRET: &str = "bootstrap-secret-fixture-value-ok";
const PASSWORD: &str = "fixture passphrase exact";
const CSRF_KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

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

impl RunningChild {
    fn start(command: &mut Command) -> Self {
        Self(Some(command.spawn().expect("start the product Hub binary")))
    }
}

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
        let mut child = RunningChild::start(
            command(&["serve"])
                .env(RUNTIME_DSN, database)
                .env(LISTEN_ADDR, "127.0.0.1:0")
                .env("AW_HUB_BOOTSTRAP_SECRET_DIGEST", bootstrap_digest())
                .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
                .env("AW_HUB_CSRF_HMAC_KEY", CSRF_KEY)
                .env("AW_HUB_DEPLOYMENT_INCARNATION", INCARNATION),
        );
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

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base))
            .header("X-AW-Version", "1.0")
    }
}

fn cookie_from(response: &Response) -> String {
    let header = response.headers()["set-cookie"].to_str().unwrap();
    let value = header
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("__Host-aw_session=")
        .unwrap();
    format!("__Host-aw_session={value}")
}

fn proof_from_cookie(cookie: &str) -> &str {
    cookie.strip_prefix("__Host-aw_session=").unwrap()
}

async fn json_ok(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-aw-version"], "1.0");
    response.json().await.unwrap()
}

async fn json_error(response: Response, status: StatusCode, code: &str) -> Value {
    assert_eq!(response.status(), status);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["error"]["code"], code);
    body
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

async fn admin_sql(pool: &PgPool, sql: &'static str) {
    sqlx::raw_sql(sql).execute(pool).await.unwrap();
}

async fn admin_stmt(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a dedicated disposable PostgreSQL 18.7 service; product CI runs explicitly"]
async fn identity_auth_acl_and_revocation() {
    let fixture = env::var(IDENTITY_ADMIN_DSN)
        .or_else(|_| env::var(ADMIN_DSN))
        .expect("provide the dedicated disposable test database URL");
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
    let expires = "2099-01-01T00:00:00.000000Z";

    let wrong_origin = hub
        .post("/v1/auth/bootstrap")
        .header("Origin", "https://evil.example")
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
    json_error(wrong_origin, StatusCode::FORBIDDEN, "origin_rejected").await;

    let created = hub
        .post("/v1/auth/bootstrap")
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
    let cookie = cookie_from(&created);
    let bootstrap = json_ok(created, StatusCode::CREATED).await;
    let workspace_a = bootstrap["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let csrf = bootstrap["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_principal = bootstrap["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let reuse = hub
        .post("/v1/auth/bootstrap")
        .header("Origin", ORIGIN)
        .json(&json!({
            "setup_secret": BOOTSTRAP_SECRET,
            "email": "other@example.test",
            "password": PASSWORD,
            "display_name": "Other",
            "workspace_name": "Second"
        }))
        .send()
        .await
        .unwrap();
    json_error(reuse, StatusCode::CONFLICT, "invalid_transition").await;

    let session = hub
        .get("/v1/auth/session")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let session_body = json_ok(session, StatusCode::OK).await;
    assert_eq!(session_body["csrf_token"], csrf);

    let no_csrf = hub
        .post("/v1/auth/logout")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    json_error(no_csrf, StatusCode::FORBIDDEN, "csrf_failed").await;

    let second = hub
        .post("/v1/workspaces")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "name": "Secondary" }))
        .send()
        .await
        .unwrap();
    let workspace_b = json_ok(second, StatusCode::CREATED).await["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let token_a = hub
        .post(&format!("/v1/workspaces/{workspace_a}/credentials"))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({
            "principal_id": owner_principal,
            "authority": { "scopes": ["workspace.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    let issued_a = json_ok(token_a, StatusCode::CREATED).await;
    let bearer_a = issued_a["token"].as_str().unwrap().to_owned();
    let credential_a = issued_a["credential"]["credential_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let cross = hub
        .get(&format!("/v1/workspaces/{workspace_b}"))
        .header("Authorization", format!("Bearer {bearer_a}"))
        .send()
        .await
        .unwrap();
    json_error(cross, StatusCode::NOT_FOUND, "not_found").await;

    let invite = hub
        .post(&format!("/v1/workspaces/{workspace_a}/invitations"))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "email": "member@example.test", "role": "member" }))
        .send()
        .await
        .unwrap();
    let invitation = json_ok(invite, StatusCode::CREATED).await;
    let invite_secret = invitation["invite_secret"].as_str().unwrap().to_owned();

    let accepted = hub
        .post("/v1/auth/invitations/accept")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": invite_secret,
            "email": "member@example.test",
            "password": PASSWORD,
            "display_name": "Member"
        }))
        .send()
        .await
        .unwrap();
    json_ok(accepted, StatusCode::OK).await;

    let members = hub
        .get(&format!("/v1/workspaces/{workspace_a}/members"))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let members = json_ok(members, StatusCode::OK).await;
    let member_id = members["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["role"] == "member")
        .unwrap()["membership_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let last_owner = members["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["role"] == "owner")
        .unwrap();
    let owner_membership = last_owner["membership_id"].as_str().unwrap();
    let owner_revision = last_owner["revision"].as_str().unwrap();
    let denied = hub
        .post(&format!(
            "/v1/workspaces/{workspace_a}/members/{owner_membership}/revoke"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "expected_revision": owner_revision, "reason": "leave" }))
        .send()
        .await
        .unwrap();
    json_error(denied, StatusCode::CONFLICT, "last_owner").await;

    let agent = hub
        .post(&format!("/v1/workspaces/{workspace_a}/agents"))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({
            "display_name": "Root agent",
            "authority": { "scopes": ["agents.session"] }
        }))
        .send()
        .await
        .unwrap();
    let agent = json_ok(agent, StatusCode::CREATED).await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    assert!(agent.get("token").is_none());

    let child = hub
        .post(&format!(
            "/v1/workspaces/{workspace_a}/agents/{agent_id}/children"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "display_name": "Child agent" }))
        .send()
        .await
        .unwrap();
    let child = json_ok(child, StatusCode::CREATED).await;
    assert!(child.get("token").is_none());
    assert!(child.get("invite_secret").is_none());
    assert_eq!(child["parent_agent_id"], agent_id);

    let protected = hub.get(&format!("/v1/workspaces/{workspace_a}"));
    let revoke = hub.post(&format!(
        "/v1/workspaces/{workspace_a}/credentials/{credential_a}/revoke"
    ));
    let (protected, revoked) = tokio::join!(
        protected
            .header("Authorization", format!("Bearer {bearer_a}"))
            .send(),
        revoke
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({ "expected_revision": "1", "reason": "containment" }))
            .send()
    );
    let protected = protected.unwrap();
    let revoked = revoked.unwrap();
    assert!(protected.status() == StatusCode::OK || protected.status() == StatusCode::UNAUTHORIZED);
    json_ok(revoked, StatusCode::OK).await;
    let after = hub
        .get(&format!("/v1/workspaces/{workspace_a}"))
        .header("Authorization", format!("Bearer {bearer_a}"))
        .send()
        .await
        .unwrap();
    json_error(after, StatusCode::UNAUTHORIZED, "invalid_credential").await;

    let _ = member_id;
    let _ = proof_from_cookie(&cookie);
}
