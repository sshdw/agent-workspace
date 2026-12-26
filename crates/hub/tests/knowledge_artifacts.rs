use std::{
    env, fs,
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
const ARTIFACT_ROOT: &str = "AW_HUB_ARTIFACT_ROOT";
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
    async fn launch(database: &str, artifacts: &str) -> Self {
        let mut child = RunningChild(Some(
            command(&["serve"])
                .env(RUNTIME_DSN, database)
                .env(LISTEN_ADDR, "127.0.0.1:0")
                .env("AW_HUB_BOOTSTRAP_SECRET_DIGEST", bootstrap_digest())
                .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
                .env("AW_HUB_CSRF_HMAC_KEY", CSRF_KEY)
                .env("AW_HUB_DEPLOYMENT_INCARNATION", INCARNATION)
                .env(ARTIFACT_ROOT, artifacts)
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

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn bootstrap_hub(hub: &Hub) -> (Value, String, String, String) {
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
    let cookie = created.headers()["set-cookie"]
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
    let csrf = bootstrap["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();

    (bootstrap, workspace, cookie, csrf)
}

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

async fn mutate(
    hub: &Hub,
    cookie: &str,
    csrf: &str,
    path: &str,
    body: Value,
    status: StatusCode,
) -> Value {
    let response = hub
        .client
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
        .unwrap();
    json_at(response, status).await
}

async fn invite_member(hub: &Hub, workspace: &str, cookie: &str, csrf: &str) -> (String, String) {
    let invited = mutate(
        hub,
        cookie,
        csrf,
        &format!("/v1/workspaces/{workspace}/invitations"),
        json!({ "email": "member@example.test", "role": "member" }),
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
            "email": "member@example.test",
            "password": PASSWORD,
            "display_name": "Member"
        }))
        .send()
        .await
        .unwrap();
    let member_cookie = accepted.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let accepted = json_at(accepted, StatusCode::OK).await;
    let member_id = accepted["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (member_cookie, member_id)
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

    (admin, runtime_url)
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn knowledge_versions_context_and_artifact_bytes() {
    let _fixture = DATABASE_FIXTURE.lock().await;
    let (admin, runtime_url) = database_fixture().await;
    let root = TempRoot(env::temp_dir().join(format!("aw-artifacts-{}", Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    assert_eq!(
        aw_persistence::local_store::write_new(&root.0, "../escaped", b"nope"),
        Err(aw_persistence::local_store::StoreError::Rejected)
    );
    assert_eq!(
        aw_persistence::local_store::write_new(&root.0, "/tmp/aw-absolute-escape", b"nope"),
        Err(aw_persistence::local_store::StoreError::Rejected)
    );
    assert!(!root.0.join("escaped").exists());
    #[cfg(unix)]
    {
        let outside = TempRoot(env::temp_dir().join(format!("aw-outside-{}", Uuid::new_v4())));
        fs::create_dir(&outside.0).unwrap();
        std::os::unix::fs::symlink(&outside.0, root.0.join("staging")).unwrap();
        assert_eq!(
            aw_persistence::local_store::write_new(&root.0, "staging/file.part", b"bytes"),
            Err(aw_persistence::local_store::StoreError::Rejected)
        );
        assert!(fs::read_dir(&outside.0).unwrap().next().is_none());
        fs::remove_file(root.0.join("staging")).unwrap();
    }

    let hub = Hub::launch(runtime_url.as_str(), root.0.to_str().unwrap()).await;
    let (_, workspace, cookie, csrf) = bootstrap_hub(&hub).await;
    let visible = project(&hub, &cookie, &csrf, &workspace, "Visible").await;
    let hidden = project(&hub, &cookie, &csrf, &workspace, "Hidden").await;

    let secret = "; rm -rf / && $(reboot)";
    let concealed = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge"),
        json!({
            "kind": "note",
            "title": "hidden-ledger-token",
            "reason": "Keep this out of the other member's search.",
            "project_id": hidden,
            "body": "hidden-ledger-token is not a command"
        }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(concealed["status"], "draft");
    assert_ne!(concealed["status"], "active");

    let (member_cookie, member_id) = invite_member(&hub, &workspace, &cookie, &csrf).await;
    mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/projects/{visible}/grants"),
        json!({ "principal_id": member_id, "authority": { "scopes": ["projects.read"] } }),
        StatusCode::CREATED,
    )
    .await;

    let member_search = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/search?q=hidden-ledger-token",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    let member_search = json_at(member_search, StatusCode::OK).await;
    assert!(member_search["items"].as_array().unwrap().is_empty());
    let concealed_id = concealed["knowledge_id"].as_str().unwrap();
    let hidden_get = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/knowledge/{concealed_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    let hidden_get = json_at(hidden_get, StatusCode::NOT_FOUND).await;
    assert_eq!(hidden_get["error"]["code"], "not_found");
    let owner_search = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/search?q=hidden-ledger-token",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let owner_search = json_at(owner_search, StatusCode::OK).await;
    assert_eq!(owner_search["items"][0]["title"], "hidden-ledger-token");

    let created_note = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge"),
        json!({
            "kind": "note",
            "title": "Runbook note",
            "reason": "Record the stored instruction.",
            "project_id": visible,
            "body": secret
        }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(created_note["body"], secret);
    assert_eq!(created_note["status"], "draft");
    let note_id = created_note["knowledge_id"].as_str().unwrap().to_owned();
    let first_version = created_note["knowledge_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let promoted = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{note_id}/promote"),
        json!({
            "expected_revision": created_note["revision"],
            "knowledge_version_id": first_version,
            "reason": "Submit the stored note."
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(promoted["status"], "proposed");
    let approved = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{note_id}/approve"),
        json!({
            "expected_revision": promoted["revision"],
            "knowledge_version_id": first_version,
            "reason": "Activate the stored note."
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(approved["status"], "active");
    assert_eq!(approved["current"], true);
    let revised = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{note_id}/versions"),
        json!({
            "expected_revision": approved["revision"],
            "title": "Runbook note",
            "reason": "Append a later draft.",
            "body": "beta-token stays data"
        }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(revised["status"], "draft");
    let second_version = revised["knowledge_version_id"].as_str().unwrap().to_owned();
    let proposed = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{note_id}/promote"),
        json!({
            "expected_revision": revised["revision"],
            "knowledge_version_id": second_version,
            "reason": "Submit the later draft."
        }),
        StatusCode::OK,
    )
    .await;
    let current = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{note_id}/approve"),
        json!({
            "expected_revision": proposed["revision"],
            "knowledge_version_id": second_version,
            "reason": "Replace the stored note."
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(current["status"], "active");
    assert_eq!(current["body"], "beta-token stays data");
    let history = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/knowledge/{note_id}/versions/{first_version}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let history = json_at(history, StatusCode::OK).await;
    assert_eq!(history["status"], "superseded");
    assert_eq!(history["body"], secret);
    assert_eq!(history["replaced_by"], second_version);

    let decision = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge"),
        json!({
            "kind": "decision",
            "title": "Architecture decision",
            "reason": "An author cannot activate this.",
            "project_id": visible,
            "body": "Keep the decision independent."
        }),
        StatusCode::CREATED,
    )
    .await;
    let decision_id = decision["knowledge_id"].as_str().unwrap();
    let decision_version = decision["knowledge_version_id"].as_str().unwrap();
    let decision_proposed = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{decision_id}/promote"),
        json!({
            "expected_revision": decision["revision"],
            "knowledge_version_id": decision_version,
            "reason": "Submit the decision."
        }),
        StatusCode::OK,
    )
    .await;
    let self_approval = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{decision_id}/approve"),
        json!({
            "expected_revision": decision_proposed["revision"],
            "knowledge_version_id": decision_version,
            "reason": "The author must not activate it."
        }),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(self_approval["error"]["code"], "permission_denied");
    let admin_invite = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/invitations"),
        json!({ "email": "admin@example.test", "role": "admin" }),
        StatusCode::CREATED,
    )
    .await;
    let admin_accepted = hub
        .client
        .post(format!("{}/v1/auth/invitations/accept", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": admin_invite["invite_secret"],
            "email": "admin@example.test",
            "password": PASSWORD,
            "display_name": "Admin"
        }))
        .send()
        .await
        .unwrap();
    let admin_cookie = admin_accepted.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let admin_accepted = json_at(admin_accepted, StatusCode::OK).await;
    let admin_csrf = admin_accepted["identity"]["csrf_token"].as_str().unwrap();
    let admin_id = admin_accepted["identity"]["principal_id"].as_str().unwrap();
    mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/projects/{visible}/grants"),
        json!({ "principal_id": admin_id, "authority": { "scopes": ["knowledge.approve", "projects.read"] } }),
        StatusCode::CREATED,
    )
    .await;
    let admin_approved = mutate(
        &hub,
        &admin_cookie,
        admin_csrf,
        &format!("/v1/workspaces/{workspace}/knowledge/{decision_id}/approve"),
        json!({
            "expected_revision": decision_proposed["revision"],
            "knowledge_version_id": decision_version,
            "reason": "An independent admin activates it."
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(admin_approved["status"], "active");

    let task = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/tasks"),
        json!({
            "project_id": visible,
            "title": "Context task",
            "description": "Stored task text.",
            "priority": 0,
            "acceptance_criteria": ["context stays explicit"]
        }),
        StatusCode::CREATED,
    )
    .await;
    // A normal browser search uses a positive, bounded page size. A tasks.read
    // grant must neither require knowledge.read nor authorize knowledge hits.
    let prefix = format!("/v1/workspaces/{workspace}");
    for name in ["Window task one", "Window task two"] {
        mutate(
            &hub,
            &cookie,
            &csrf,
            &format!("{prefix}/tasks"),
            json!({
                "project_id": hidden, "title": name, "description": "Synthetic permission test",
                "priority": 0, "acceptance_criteria": ["Scoped search"]
            }),
            StatusCode::CREATED,
        )
        .await;
    }
    async fn search_page(hub: &Hub, cookie: &str, path: &str, status: StatusCode) -> Value {
        let response = hub
            .client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap();
        json_at(response, status).await
    }
    let filter = format!("{prefix}/search?q=Window+task&kind=task&project_id={hidden}&limit=1");
    let all = format!("{prefix}/search?q=Window+task&limit=40");
    assert_eq!(
        search_page(&hub, &member_cookie, &all, StatusCode::OK).await["items"],
        json!([])
    );
    let task_grant = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("{prefix}/projects/{hidden}/grants"),
        json!({
            "principal_id": member_id, "authority":{"scopes":["tasks.read"]}
        }),
        StatusCode::CREATED,
    )
    .await;
    let unchanged_knowledge =
        format!("{prefix}/search?q=hidden-ledger-token&project_id={hidden}&limit=40");
    assert!(
        search_page(&hub, &member_cookie, &unchanged_knowledge, StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let first = search_page(&hub, &member_cookie, &filter, StatusCode::OK).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["ref"]["kind"], "task");
    let cursor = first["next_cursor"].as_str().unwrap();
    let continuation = format!("{filter}&page_cursor={cursor}");
    let next = search_page(&hub, &member_cookie, &continuation, StatusCode::OK).await;
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_ne!(
        first["items"][0]["ref"]["id"],
        next["items"][0]["ref"]["id"]
    );
    assert!(next["next_cursor"].is_null());
    assert_eq!(
        search_page(&hub, &member_cookie, &all, StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    for invalid in ["limit=0", "limit=201", "limit=1&limit=2"] {
        search_page(
            &hub,
            &member_cookie,
            &format!("{prefix}/search?q=Window&{invalid}"),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let grant_id = task_grant["project_grant_id"].as_str().unwrap();
    mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("{prefix}/projects/{hidden}/grants/{grant_id}/revoke"),
        json!({
            "expected_revision":task_grant["revision"], "reason":"Synthetic search grant revoked"
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        search_page(&hub, &member_cookie, &all, StatusCode::OK).await["items"],
        json!([])
    );
    assert_eq!(
        search_page(&hub, &member_cookie, &filter, StatusCode::OK).await["items"],
        json!([])
    );
    assert_eq!(
        search_page(&hub, &member_cookie, &continuation, StatusCode::CONFLICT).await["error"]["code"],
        "scope_changed"
    );
    let task_id = task["task_id"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO aw.task_knowledge (workspace_id, task_id, knowledge_version_id, required)
         VALUES ($1, $2, $3, true)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(task_id).unwrap())
    .bind(Uuid::parse_str(&first_version).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let context = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/context",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let context = json_at(context, StatusCode::OK).await;
    assert!(
        context["missing_required"]
            .as_array()
            .unwrap()
            .contains(&json!("stale"))
    );
    let stale_check = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/tasks/{task_id}/context/check"),
        json!({
            "context_version": "v1.00000000000000000000000000000000",
            "task_revision": context["task_revision"]
        }),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale_check["error"]["code"], "context_stale");
    let fresh = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/context/check",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({
            "context_version": context["context_version"],
            "task_revision": context["task_revision"]
        }))
        .send()
        .await
        .unwrap();
    let fresh = json_at(fresh, StatusCode::OK).await;
    assert_eq!(fresh["context_version"], context["context_version"]);
    let rendered = fresh.to_string();
    assert!(rendered.contains(secret));
    assert!(!rendered.contains("generated summary"));
    sqlx::query(
        "INSERT INTO aw.task_knowledge (workspace_id, task_id, knowledge_version_id, required)
         VALUES ($1, $2, $3, true)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(task_id).unwrap())
    .bind(Uuid::parse_str(concealed["knowledge_version_id"].as_str().unwrap()).unwrap())
    .execute(&admin)
    .await
    .unwrap();
    let member_context = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/context",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    let member_context = json_at(member_context, StatusCode::OK).await;
    assert!(
        member_context["missing_required"]
            .as_array()
            .unwrap()
            .contains(&json!("unknown"))
    );
    assert!(!member_context.to_string().contains("hidden-ledger-token"));

    let good = b"artifact-bytes-v1";
    let good_sha = hex(&Sha256::digest(good));
    let stage_artifact = |upload: &str, bytes: &[u8]| {
        hub.client
            .put(format!(
                "{}/v1/workspaces/{workspace}/artifact-uploads/{upload}/content",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/octet-stream")
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body(bytes.to_vec())
            .send()
    };
    let bad_upload = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifact-uploads"),
        json!({
            "name": "evidence.bin",
            "media_type": "text/plain",
            "size_bytes": good.len().to_string(),
            "sha256": good_sha,
            "project_id": visible
        }),
        StatusCode::CREATED,
    )
    .await;
    let bad_id = bad_upload["upload_id"].as_str().unwrap();
    let mismatch = stage_artifact(bad_id, b"different").await.unwrap();
    let mismatch = json_at(mismatch, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(mismatch["error"]["code"], "integrity_mismatch");
    let versions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.artifact_versions WHERE workspace_id = $1")
            .bind(Uuid::parse_str(&workspace).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(versions, 0);

    let upload = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifact-uploads"),
        json!({
            "name": "evidence.bin",
            "media_type": "text/plain",
            "size_bytes": good.len().to_string(),
            "sha256": good_sha,
            "project_id": visible
        }),
        StatusCode::CREATED,
    )
    .await;
    let upload_id = upload["upload_id"].as_str().unwrap();
    let staged = stage_artifact(upload_id, good).await.unwrap();
    let staged = json_at(staged, StatusCode::OK).await;
    assert_eq!(staged["status"], "staged");
    let unpublished: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.artifact_versions WHERE workspace_id = $1")
            .bind(Uuid::parse_str(&workspace).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(
        unpublished, 0,
        "a crash before publish must leave the upload unpublished"
    );
    let published = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifact-uploads/{upload_id}/publish"),
        json!({}),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(published["sha256"], good_sha);
    let artifact_id = published["artifact_id"].as_str().unwrap();
    let version_id = published["artifact_version_id"].as_str().unwrap();
    let downloaded = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions/{version_id}/content",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(
        downloaded.headers().get("content-type").unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        downloaded.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert_eq!(downloaded.bytes().await.unwrap().as_ref(), good);

    let newer_bytes = b"artifact-bytes-v2-and-more";
    let upload = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifact-uploads"),
        json!({
            "name": "evidence.bin",
            "media_type": "text/plain",
            "size_bytes": newer_bytes.len().to_string(),
            "sha256": hex(&Sha256::digest(newer_bytes)),
            "artifact_id": artifact_id,
            "expected_artifact_revision": published["revision"]
        }),
        StatusCode::CREATED,
    )
    .await;
    let upload_id = upload["upload_id"].as_str().unwrap();
    let staged = stage_artifact(upload_id, newer_bytes).await.unwrap();
    assert_eq!(json_at(staged, StatusCode::OK).await["status"], "staged");
    let newer = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifact-uploads/{upload_id}/publish"),
        json!({ "expected_artifact_revision": published["revision"] }),
        StatusCode::CREATED,
    )
    .await;
    let newer_id = newer["artifact_version_id"].as_str().unwrap();
    let tombstone = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions/{version_id}/tombstone"),
        json!({ "expected_revision": newer["revision"], "reason": "Retain the history without serving bytes." }),
        StatusCode::OK,
    )
    .await;
    assert!(tombstone.get("tombstoned_at").is_some());
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.artifact_versions WHERE workspace_id = $1 AND artifact_version_id = $2",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(version_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(retained, 1);
    let withdrawn = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions/{version_id}/content",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(withdrawn.status(), StatusCode::NOT_FOUND);

    let history = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let mut expected = Vec::new();
    for id in [newer_id, version_id] {
        let exact = hub
            .client
            .get(format!(
                "{}/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions/{id}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        let mut item = json_at(exact, StatusCode::OK).await;
        item["author"] = Value::Null;
        expected.push(item);
    }
    assert_eq!(
        json_at(history, StatusCode::OK).await,
        json!({"items": expected, "next_cursor": null})
    );

    verify_canonical_visibility_d8a(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_list_knowledge(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_list_knowledge_versions(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_get_artifact(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_list_artifacts(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_list_folders(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_create_folder(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_update_folder(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_upload_readback(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_archive_folder(&hub, &admin, &workspace, &cookie, &csrf).await;
    verify_artifact_lifecycle(&hub, &admin, &root.0, &workspace, &cookie, &csrf).await;
    verify_abort_upload(&hub, &admin, &root.0, &workspace, &cookie, &csrf).await;
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn artifact_version_history_reads_without_local_store() {
    let _fixture = DATABASE_FIXTURE.lock().await;
    let (admin, runtime_url) = database_fixture().await;
    let root = TempRoot(env::temp_dir().join(format!("aw-artifacts-{}", Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    let hub = Hub::launch(runtime_url.as_str(), root.0.to_str().unwrap()).await;
    let (bootstrap, workspace, cookie, csrf) = bootstrap_hub(&hub).await;
    let visible = project(&hub, &cookie, &csrf, &workspace, "Version history").await;
    let (member_cookie, member_id) = invite_member(&hub, &workspace, &cookie, &csrf).await;
    let member_project_grant = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/projects/{visible}/grants"),
        json!({ "principal_id": member_id, "authority": { "scopes": ["projects.read"] } }),
        StatusCode::CREATED,
    )
    .await;

    let workspace_uuid = Uuid::parse_str(&workspace).unwrap();
    let project_uuid = Uuid::parse_str(&visible).unwrap();
    let folder = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'Archive')",
    )
    .bind(workspace_uuid)
    .bind(folder)
    .bind(project_uuid)
    .execute(&admin)
    .await
    .unwrap();
    let mut artifact = None::<Uuid>;
    // These uploads use real browser authority. Seed the persisted publication
    // metadata to test the read route on hosts without a supported local store.
    // The other hosted scenario performs actual byte staging and publication.
    let lower = Uuid::from_u128(1);
    let higher = Uuid::from_u128(2);
    for (ordinal, id) in [(1_i64, higher), (2, lower)] {
        let upload = mutate(
            &hub,
            &cookie,
            &csrf,
            &format!("/v1/workspaces/{workspace}/artifact-uploads"),
            json!({
                "project_id": visible,
                "folder_id": folder,
                "artifact_id": artifact,
                "expected_artifact_revision": artifact.map(|_| ordinal.to_string()),
                "name": "history.bin",
                "media_type": "application/octet-stream",
                "size_bytes": ordinal.to_string(),
                "sha256": hex(&Sha256::digest(ordinal.to_le_bytes()))
            }),
            StatusCode::CREATED,
        )
        .await;
        let upload = Uuid::parse_str(upload["upload_id"].as_str().unwrap()).unwrap();
        let mut tx = admin.begin().await.unwrap();
        let artifact_id: Uuid = sqlx::query_scalar(
            "WITH intent AS (
                UPDATE aw.artifact_uploads SET state = 'published', finished_at = now()
                WHERE workspace_id = $1 AND upload_id = $2
                RETURNING *
             )
             INSERT INTO aw.artifact_versions (
                workspace_id, artifact_version_id, artifact_id, upload_id, version,
                published_by_principal_id, sha256, byte_count, media_type, published_at
             )
             SELECT workspace_id, $3, artifact_id, upload_id, $4,
                created_by_principal_id, expected_sha256, expected_byte_count,
                'application/octet-stream', now()
             FROM intent RETURNING artifact_id",
        )
        .bind(workspace_uuid)
        .bind(upload)
        .bind(id)
        .bind(ordinal)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE aw.artifacts SET revision = revision + 1
             WHERE workspace_id = $1 AND artifact_id = $2",
        )
        .bind(workspace_uuid)
        .bind(artifact_id)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        artifact = Some(artifact_id);
    }
    let artifact = artifact.unwrap();
    // Force a timestamp tie to exercise the UUID tie-break across a page.
    sqlx::query(
        "UPDATE aw.artifact_versions SET published_at = (
            SELECT max(published_at) FROM aw.artifact_versions
            WHERE workspace_id = $1 AND artifact_id = $2
         ) WHERE workspace_id = $1 AND artifact_id = $2",
    )
    .bind(workspace_uuid)
    .bind(artifact)
    .execute(&admin)
    .await
    .unwrap();
    let artifact_id = &artifact.to_string();
    let newer_id = &lower.to_string();
    let version_id = &higher.to_string();
    let tombstone = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!(
            "/v1/workspaces/{workspace}/artifacts/{artifact_id}/versions/{version_id}/tombstone"
        ),
        json!({"expected_revision": "3", "reason": "Keep the retained version metadata."}),
        StatusCode::OK,
    )
    .await;
    let empty_artifact: Uuid = sqlx::query_scalar(
        "INSERT INTO aw.artifacts (workspace_id, artifact_id, project_id, created_by_principal_id, name, created_at)
         SELECT workspace_id, $3, project_id, created_by_principal_id, 'empty.bin', now()
         FROM aw.artifacts WHERE workspace_id = $1 AND artifact_id = $2 RETURNING artifact_id",
    )
    .bind(workspace_uuid)
    .bind(artifact)
    .bind(Uuid::new_v4())
    .fetch_one(&admin)
    .await
    .unwrap();
    let workspace_uuid = Uuid::parse_str(&workspace).unwrap();
    let versions_url = |space: &str, artifact: &str| {
        format!(
            "{}/v1/workspaces/{space}/artifacts/{artifact}/versions",
            hub.base
        )
    };
    let read = |url: &str| hub.client.get(url).header("X-AW-Version", "1.0");
    let read_owner = |url: &str| read(url).header("Cookie", &cookie).send();
    let versions = versions_url(&workspace, artifact_id);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((now() + interval '1 day') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    let issued = mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/credentials"),
        json!({
            "principal_id": bootstrap["identity"]["principal_id"],
            "authority": { "scopes": ["artifacts.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await;
    let token = issued["token"].as_str().unwrap();

    // The history and exact-version reads share the metadata. The collection
    // withholds the independently authorized author and exposes no optional links.
    let mut expected = Vec::new();
    for id in [newer_id, version_id] {
        let response = read_owner(&format!("{versions}/{id}")).await.unwrap();
        let mut item = json_at(response, StatusCode::OK).await;
        assert_eq!(item["revision"], tombstone["revision"]);
        item["author"] = Value::Null;
        expected.push(item);
    }
    assert!(expected[0].get("tombstoned_at").is_none());
    assert_eq!(expected[1]["tombstoned_at"], tombstone["tombstoned_at"]);

    let page_one = format!("{versions}?limit=1");
    let first = read_owner(&page_one).await.unwrap();
    assert_eq!(first.headers()["cache-control"], "no-store");
    assert_eq!(first.headers()["x-aw-version"], "1.0");
    assert!(first.headers().contains_key("x-request-id"));
    let first = json_at(first, StatusCode::OK).await;
    assert_eq!(first["items"], json!([expected[0]]));
    let cursor = first["next_cursor"].as_str().unwrap();
    let continuation = format!("{page_one}&page_cursor={cursor}");
    let second = read_owner(&continuation).await.unwrap();
    assert_eq!(
        json_at(second, StatusCode::OK).await,
        json!({ "items": [expected[1]], "next_cursor": null })
    );
    let full_page = json!({ "items": expected, "next_cursor": null });
    let all = read(&versions).bearer_auth(token).send().await.unwrap();
    assert_eq!(json_at(all, StatusCode::OK).await, full_page);
    let member = read(&versions)
        .header("Cookie", &member_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(json_at(member, StatusCode::OK).await, full_page);

    let empty = versions_url(&workspace, &empty_artifact.to_string());
    let response = read_owner(&empty).await.unwrap();
    assert_eq!(
        json_at(response, StatusCode::OK).await,
        json!({ "items": [], "next_cursor": null })
    );
    for url in [
        format!("{empty}?limit=1&page_cursor={cursor}"),
        format!("{versions}?limit=2&page_cursor={cursor}"),
        format!("{continuation}x"),
    ] {
        let response = read_owner(&url).await.unwrap();
        assert_eq!(
            json_at(response, StatusCode::BAD_REQUEST).await["error"]["code"],
            "cursor_invalid"
        );
    }
    for url in [
        format!("{versions}?limit=201"),
        format!("{versions}?limit=1&limit=1"),
    ] {
        assert_eq!(
            read_owner(&url).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let response = read(&continuation).bearer_auth(token).send().await.unwrap();
    assert_eq!(
        json_at(response, StatusCode::BAD_REQUEST).await["error"]["code"],
        "cursor_invalid"
    );
    let foreign = versions_url(&Uuid::new_v4().to_string(), artifact_id);
    let response = read(&foreign).bearer_auth(token).send().await.unwrap();
    assert_eq!(
        json_at(response, StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    assert_eq!(
        read(&versions).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mixed = read(&versions)
        .bearer_auth(token)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(mixed.status(), StatusCode::UNAUTHORIZED);

    sqlx::query(
        "UPDATE aw.folders SET archived_at = now() WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(workspace_uuid)
    .bind(folder)
    .execute(&admin)
    .await
    .unwrap();
    let hidden_folder = read_owner(&versions).await.unwrap();
    assert_eq!(
        json_at(hidden_folder, StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    sqlx::query(
        "UPDATE aw.folders SET archived_at = NULL WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(workspace_uuid)
    .bind(folder)
    .execute(&admin)
    .await
    .unwrap();

    let grant = member_project_grant["project_grant_id"].as_str().unwrap();
    mutate(
        &hub,
        &cookie,
        &csrf,
        &format!("/v1/workspaces/{workspace}/projects/{visible}/grants/{grant}/revoke"),
        json!({ "expected_revision": member_project_grant["revision"], "reason": "Check concealed artifact histories." }),
        StatusCode::OK,
    )
    .await;
    let stale = read_owner(&continuation).await.unwrap();
    assert_eq!(
        json_at(stale, StatusCode::CONFLICT).await["error"]["code"],
        "scope_changed"
    );
    let missing = versions_url(&workspace, &Uuid::new_v4().to_string());
    for url in [versions, missing] {
        let hidden = read(&url)
            .header("Cookie", &member_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            json_at(hidden, StatusCode::NOT_FOUND).await["error"]["code"],
            "not_found"
        );
    }
}

/// End-to-end BLK-18 / D8 A verification: Knowledge detail, Artifact detail/download,
/// Search, and Collections share ONE canonical project-visibility evaluator.
async fn verify_canonical_visibility_d8a(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        let response = hub
            .client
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
            .unwrap();
        json_at(response, status).await
    };

    let restricted_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "D8A Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "D8A Workspace", "visibility": "workspace", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed an exact-title (rank 0) hit in the restricted project and a lower-ranked
    // (rank 1) hit in the workspace-visible project, plus artifacts and tasks.
    let restricted_knowledge = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "d8a-sentinel",
            "reason": "Exact title hit inside restricted project.",
            "project_id": restricted_project,
            "body": "restricted body for d8a-sentinel"
        }),
        StatusCode::CREATED,
    )
    .await;
    let restricted_k_id = restricted_knowledge["knowledge_id"].as_str().unwrap();
    let restricted_kv_id = restricted_knowledge["knowledge_version_id"]
        .as_str()
        .unwrap();

    let workspace_knowledge = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "guide covering d8a-sentinel details",
            "reason": "Lower-ranked visible hit inside workspace project.",
            "project_id": workspace_project,
            "body": "visible workspace knowledge"
        }),
        StatusCode::CREATED,
    )
    .await;
    let workspace_k_id = workspace_knowledge["knowledge_id"].as_str().unwrap();

    let publish_artifact = |project_id: &str, name: &str, bytes: &[u8]| {
        let prefix = prefix.clone();
        let project_id = project_id.to_owned();
        let name = name.to_owned();
        let bytes = bytes.to_vec();
        async move {
            let sha = hex(&Sha256::digest(&bytes));
            let upload = post_human(
                format!("{prefix}/artifact-uploads"),
                json!({
                    "name": name,
                    "media_type": "text/plain",
                    "size_bytes": bytes.len().to_string(),
                    "sha256": sha,
                    "project_id": project_id
                }),
                StatusCode::CREATED,
            )
            .await;
            let upload_id = upload["upload_id"].as_str().unwrap();
            let staged = hub
                .client
                .put(format!(
                    "{}{prefix}/artifact-uploads/{upload_id}/content",
                    hub.base
                ))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/octet-stream")
                .header("Origin", ORIGIN)
                .header("Cookie", cookie)
                .header("X-AW-CSRF", csrf)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .body(bytes)
                .send()
                .await
                .unwrap();
            json_at(staged, StatusCode::OK).await;
            let published = post_human(
                format!("{prefix}/artifact-uploads/{upload_id}/publish"),
                json!({}),
                StatusCode::CREATED,
            )
            .await;
            (
                published["artifact_id"].as_str().unwrap().to_owned(),
                published["artifact_version_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    };
    let (restricted_art_id, restricted_art_ver) = publish_artifact(
        &restricted_project,
        "d8a-restricted.txt",
        b"restricted-bytes",
    )
    .await;
    let (workspace_art_id, workspace_art_ver) =
        publish_artifact(&workspace_project, "d8a-workspace.txt", b"workspace-bytes").await;

    post_human(
        format!("{prefix}/tasks"),
        json!({
            "project_id": restricted_project,
            "title": "d8a-restricted-task",
            "description": "Task inside restricted project",
            "priority": 1,
            "acceptance_criteria": ["canonical visibility"]
        }),
        StatusCode::CREATED,
    )
    .await;

    // Create an agent owned by the workspace owner (owner already holds direct grant on restricted_project).
    let agent = post_human(
        format!("{prefix}/agents"),
        json!({ "display_name": "D8A Visibility Agent" }),
        StatusCode::CREATED,
    )
    .await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let full_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": {
                "scopes": [
                    "workspace.read", "projects.read", "tasks.read",
                    "knowledge.read", "artifacts.read"
                ]
            },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let narrow_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["workspace.read", "tasks.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent_get = |path: &str, token: &str| {
        let url = format!("{}{path}", hub.base);
        let token = token.to_owned();
        async move {
            hub.client
                .get(url)
                .header("X-AW-Version", "1.0")
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
        }
    };

    // Workspace-visible project is allowed when actor ceiling permits, denied when ceiling forbids.
    json_at(
        agent_get(&format!("{prefix}/knowledge/{workspace_k_id}"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    json_at(
        agent_get(
            &format!("{prefix}/artifacts/{workspace_art_id}/versions/{workspace_art_ver}"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        json_at(
            agent_get(
                &format!("{prefix}/knowledge/{workspace_k_id}"),
                &narrow_token
            )
            .await,
            StatusCode::FORBIDDEN,
        )
        .await["error"]["code"],
        "permission_denied"
    );
    assert_eq!(
        json_at(
            agent_get(
                &format!("{prefix}/artifacts/{workspace_art_id}/versions/{workspace_art_ver}"),
                &narrow_token,
            )
            .await,
            StatusCode::FORBIDDEN,
        )
        .await["error"]["code"],
        "permission_denied"
    );

    let restricted_paths = [
        format!("{prefix}/knowledge/{restricted_k_id}"),
        format!("{prefix}/knowledge/{restricted_k_id}/versions/{restricted_kv_id}"),
        format!("{prefix}/artifacts/{restricted_art_id}/versions"),
        format!("{prefix}/artifacts/{restricted_art_id}/versions/{restricted_art_ver}"),
        format!("{prefix}/artifacts/{restricted_art_id}/versions/{restricted_art_ver}/content"),
        format!("{prefix}/projects/{restricted_project}"),
        format!("{prefix}/tasks?project_id={restricted_project}"),
    ];
    let search_sentinel = format!("{prefix}/search?q=d8a-sentinel&limit=10");

    // (a) Owner-only grant: agent has NO direct grant -> hidden across detail, download,
    // collection, and search; hidden exact-title hit does not affect visible search results.
    for path in &restricted_paths {
        let hidden = json_at(agent_get(path, &full_token).await, StatusCode::NOT_FOUND).await;
        assert_eq!(hidden["error"]["code"], "not_found", "{path}");
    }
    let owner_only_search = json_at(
        agent_get(&search_sentinel, &full_token).await,
        StatusCode::OK,
    )
    .await;
    let items = owner_only_search["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["ref"]["id"], workspace_k_id);
    assert!(owner_only_search["next_cursor"].is_null());

    // (b) Both owner + agent direct grants -> allowed across Knowledge detail, Artifact
    // detail/download, Collection, and Search (exact-title hit now ranks first).
    let agent_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": {
                "scopes": ["projects.read", "tasks.read", "knowledge.read", "artifacts.read"]
            }
        }),
        StatusCode::CREATED,
    )
    .await;
    let agent_grant_id = agent_grant["project_grant_id"].as_str().unwrap();

    for path in &restricted_paths {
        let response = agent_get(path, &full_token).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    let both_search = json_at(
        agent_get(&search_sentinel, &full_token).await,
        StatusCode::OK,
    )
    .await;
    let both_items = both_search["items"].as_array().unwrap();
    assert_eq!(both_items.len(), 2);
    assert_eq!(both_items[0]["ref"]["id"], restricted_k_id);
    assert_eq!(both_items[1]["ref"]["id"], workspace_k_id);

    // Structured grant (non-action-list-only) must NOT grant access across any path.
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let agent_grant_uuid = Uuid::parse_str(agent_grant_id).unwrap();
    sqlx::query(
        "UPDATE aw.project_grants SET permission_scope = $3
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .bind(json!({
        "scopes": ["projects.read", "tasks.read", "knowledge.read", "artifacts.read"],
        "task_ids": []
    }))
    .execute(admin)
    .await
    .unwrap();
    for path in &restricted_paths {
        let hidden = json_at(agent_get(path, &full_token).await, StatusCode::NOT_FOUND).await;
        assert_eq!(hidden["error"]["code"], "not_found", "structured: {path}");
    }
    let structured_search = json_at(
        agent_get(&search_sentinel, &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(structured_search["items"].as_array().unwrap().len(), 1);
    assert_eq!(structured_search["items"][0]["ref"]["id"], workspace_k_id);
    // Restore clean flat grant for next matrix cells.
    sqlx::query(
        "UPDATE aw.project_grants SET permission_scope = $3
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .bind(json!({
        "scopes": ["projects.read", "tasks.read", "knowledge.read", "artifacts.read"]
    }))
    .execute(admin)
    .await
    .unwrap();

    // (c) Agent-only grant (revoke owner's grant while agent's grant stays active) -> hidden everywhere.
    let owner_principal: Uuid = sqlx::query_scalar(
        "SELECT owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    let owner_grant_id: Uuid = sqlx::query_scalar(
        "SELECT grant_id FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3 AND revoked_at IS NULL",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&restricted_project).unwrap())
    .bind(owner_principal)
    .fetch_one(admin)
    .await
    .unwrap();
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{owner_grant_id}/revoke"),
        json!({ "expected_revision": "1", "reason": "BLK-18 agent-only matrix cell" }),
        StatusCode::OK,
    )
    .await;
    for path in &restricted_paths {
        let hidden = json_at(agent_get(path, &full_token).await, StatusCode::NOT_FOUND).await;
        assert_eq!(hidden["error"]["code"], "not_found", "agent-only: {path}");
    }
    let agent_only_search = json_at(
        agent_get(&search_sentinel, &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(agent_only_search["items"].as_array().unwrap().len(), 1);
    assert_eq!(agent_only_search["items"][0]["ref"]["id"], workspace_k_id);

    // (d) Neither grant (revoke agent's grant too) -> hidden everywhere.
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{agent_grant_id}/revoke"),
        json!({ "expected_revision": "1", "reason": "BLK-18 neither-grant matrix cell" }),
        StatusCode::OK,
    )
    .await;
    for path in &restricted_paths {
        let hidden = json_at(agent_get(path, &full_token).await, StatusCode::NOT_FOUND).await;
        assert_eq!(hidden["error"]["code"], "not_found", "neither: {path}");
    }
    let neither_search = json_at(
        agent_get(&search_sentinel, &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(neither_search["items"].as_array().unwrap().len(), 1);
    assert_eq!(neither_search["items"][0]["ref"]["id"], workspace_k_id);
}

/// End-to-end P1-BE-14 verification for `listKnowledge` (`GET /v1/workspaces/{workspace_id}/knowledge`).
async fn verify_list_knowledge(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        let response = hub
            .client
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
            .unwrap();
        json_at(response, status).await
    };

    let restricted_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LK Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LK Workspace", "visibility": "workspace", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Seed workspace-level item (project_id = None), workspace-visible project item
    //    (with active version), and a NEWEST restricted-project item (so it would rank
    //    first under default sort=newest if not filtered before sort/pagination).
    let ws_item = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "runbook",
            "title": "lk-workspace-level-runbook",
            "reason": "Workspace-level runbook for listKnowledge.",
            "body": "workspace level content"
        }),
        StatusCode::CREATED,
    )
    .await;
    let ws_kv_id = ws_item["knowledge_version_id"].as_str().unwrap().to_owned();

    let proj_item = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "spec",
            "title": "lk-visible-project-spec",
            "reason": "Visible project spec for listKnowledge.",
            "project_id": workspace_project,
            "body": "visible project spec body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let proj_k_id = proj_item["knowledge_id"].as_str().unwrap().to_owned();
    let proj_kv_id = proj_item["knowledge_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let proj_proposed = post_human(
        format!("{prefix}/knowledge/{proj_k_id}/promote"),
        json!({
            "expected_revision": proj_item["revision"],
            "knowledge_version_id": proj_kv_id,
            "reason": "Submit spec."
        }),
        StatusCode::OK,
    )
    .await;
    let proj_active = post_human(
        format!("{prefix}/knowledge/{proj_k_id}/approve"),
        json!({
            "expected_revision": proj_proposed["revision"],
            "knowledge_version_id": proj_kv_id,
            "reason": "Approve spec."
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(proj_active["status"], "active");

    // Seed restricted item LAST so its created_at is newest (first under sort=default).
    let restricted_item = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "runbook",
            "title": "lk-restricted-newest-runbook",
            "reason": "Hidden newest runbook inside restricted project.",
            "project_id": restricted_project,
            "body": "restricted runbook body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let restricted_kv_id = restricted_item["knowledge_version_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Create an agent owned by the workspace owner.
    let agent = post_human(
        format!("{prefix}/agents"),
        json!({ "display_name": "LK List Agent" }),
        StatusCode::CREATED,
    )
    .await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let full_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["workspace.read", "knowledge.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let no_knowledge_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["workspace.read", "tasks.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent_get = |path: &str, token: &str| {
        let url = format!("{}{path}", hub.base);
        let token = token.to_owned();
        async move {
            hub.client
                .get(url)
                .header("X-AW-Version", "1.0")
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
        }
    };

    // Unauthenticated -> 401; missing knowledge.read ceiling -> 403 permission_denied.
    let unauth = hub
        .client
        .get(format!("{}{prefix}/knowledge", hub.base))
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let denied = json_at(
        agent_get(&format!("{prefix}/knowledge"), &no_knowledge_token).await,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(denied["error"]["code"], "permission_denied");

    // Invalid filters and unknown parameters -> 400.
    for bad_query in [
        "kind=not_a_kind",
        "status=not_a_status",
        "sort=newest",
        "page_size=10",
        "limit=0",
        "limit=201",
        "project_id=not-a-uuid",
    ] {
        json_at(
            agent_get(&format!("{prefix}/knowledge?{bad_query}"), &full_token).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let bad_cursor = json_at(
        agent_get(
            &format!("{prefix}/knowledge?page_cursor=invalid_cursor_token_1234"),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(bad_cursor["error"]["code"], "cursor_invalid");

    // (a) Owner-only grant on restricted_project:
    //     - Restricted item is hidden from unfiltered and kind=runbook listings.
    //     - Workspace-level item and workspace-visible project item are both returned.
    //     - Hidden restricted project_id filter returns 404 identical to nonexistent project_id.
    let owner_only_runbooks = json_at(
        agent_get(&format!("{prefix}/knowledge?kind=runbook"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    let runbook_ids: Vec<&str> = owner_only_runbooks["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["knowledge_version_id"].as_str().unwrap())
        .collect();
    assert_eq!(runbook_ids, vec![ws_kv_id.as_str()]);
    assert!(owner_only_runbooks["next_cursor"].is_null());

    let hidden_filter = json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={restricted_project}"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    let missing_filter = json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={}", Uuid::new_v4()),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(hidden_filter["error"]["code"], "not_found");
    assert_eq!(missing_filter["error"]["code"], "not_found");

    // Field-for-field match with getKnowledge on the visible spec item.
    let spec_page = json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={workspace_project}&kind=spec&status=active"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(spec_page["items"].as_array().unwrap().len(), 1);
    let direct_get = json_at(
        agent_get(&format!("{prefix}/knowledge/{proj_k_id}"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(spec_page["items"][0], direct_get);

    // Pagination & sort (default newest-first vs oldest-first) when restricted item is hidden:
    // The hidden newest restricted item must not affect count, order, or cursor.
    let page1 = json_at(
        agent_get(&format!("{prefix}/knowledge?limit=1"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(page1["items"].as_array().unwrap().len(), 1);
    assert_eq!(page1["items"][0]["knowledge_version_id"], proj_kv_id);
    let cursor1 = page1["next_cursor"].as_str().unwrap().to_owned();
    // Replaying cursor under different sort -> 400 cursor_invalid.
    let wrong_sort = json_at(
        agent_get(
            &format!("{prefix}/knowledge?limit=1&sort=oldest&page_cursor={cursor1}"),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(wrong_sort["error"]["code"], "cursor_invalid");
    let page2 = json_at(
        agent_get(
            &format!("{prefix}/knowledge?limit=1&page_cursor={cursor1}"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(page2["items"][0]["knowledge_version_id"], ws_kv_id);

    // (b) Grant agent direct knowledge.read on restricted_project (both owner + agent grants):
    //     - Restricted newest runbook now ranks first under default sort, last under sort=oldest.
    //     - project_id=<restricted> now returns 200 with the restricted item.
    //     - Prior cursor1 (minted before grant) fails with 409 scope_changed.
    let agent_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["knowledge.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let agent_grant_id = agent_grant["project_grant_id"].as_str().unwrap().to_owned();

    let stale_after_grant = json_at(
        agent_get(
            &format!("{prefix}/knowledge?limit=1&page_cursor={cursor1}"),
            &full_token,
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale_after_grant["error"]["code"], "scope_changed");

    let both_default = json_at(
        agent_get(
            &format!("{prefix}/knowledge?kind=runbook&sort=default"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let default_ids: Vec<&str> = both_default["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["knowledge_version_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        default_ids,
        vec![restricted_kv_id.as_str(), ws_kv_id.as_str()]
    );

    let both_oldest = json_at(
        agent_get(
            &format!("{prefix}/knowledge?kind=runbook&sort=oldest"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let oldest_ids: Vec<&str> = both_oldest["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["knowledge_version_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        oldest_ids,
        vec![ws_kv_id.as_str(), restricted_kv_id.as_str()]
    );

    let restricted_filtered = json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={restricted_project}"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(restricted_filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        restricted_filtered["items"][0]["knowledge_version_id"],
        restricted_kv_id
    );

    // Mint a cursor while both grants are active, then revoke owner grant (agent-only cell).
    let both_page1 = json_at(
        agent_get(
            &format!("{prefix}/knowledge?kind=runbook&limit=1"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let both_cursor = both_page1["next_cursor"].as_str().unwrap().to_owned();

    // (c) Agent-only grant (revoke owner's grant while agent's grant stays active):
    //     - Restricted item is hidden again; project_id=<restricted> returns 404.
    //     - both_cursor fails with 409 scope_changed.
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let owner_principal: Uuid = sqlx::query_scalar(
        "SELECT owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    let owner_grant_id: Uuid = sqlx::query_scalar(
        "SELECT grant_id FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3 AND revoked_at IS NULL",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&restricted_project).unwrap())
    .bind(owner_principal)
    .fetch_one(admin)
    .await
    .unwrap();
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{owner_grant_id}/revoke"),
        json!({ "expected_revision": "1", "reason": "LK agent-only matrix cell" }),
        StatusCode::OK,
    )
    .await;

    let agent_only_runbooks = json_at(
        agent_get(&format!("{prefix}/knowledge?kind=runbook"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(agent_only_runbooks["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        agent_only_runbooks["items"][0]["knowledge_version_id"],
        ws_kv_id
    );
    json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={restricted_project}"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    let scope_changed = json_at(
        agent_get(
            &format!("{prefix}/knowledge?kind=runbook&limit=1&page_cursor={both_cursor}"),
            &full_token,
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(scope_changed["error"]["code"], "scope_changed");

    // (d) Neither grant (revoke agent's grant too) -> restricted item remains hidden.
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{agent_grant_id}/revoke"),
        json!({ "expected_revision": "1", "reason": "LK neither-grant matrix cell" }),
        StatusCode::OK,
    )
    .await;
    let neither_runbooks = json_at(
        agent_get(&format!("{prefix}/knowledge?kind=runbook"), &full_token).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(neither_runbooks["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        neither_runbooks["items"][0]["knowledge_version_id"],
        ws_kv_id
    );
    json_at(
        agent_get(
            &format!("{prefix}/knowledge?project_id={restricted_project}"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
}

/// End-to-end P1-BE-14 verification for `listKnowledgeVersions`
/// (`GET /v1/workspaces/{workspace_id}/knowledge/{knowledge_id}/versions`).
async fn verify_list_knowledge_versions(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        let response = hub
            .client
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
            .unwrap();
        json_at(response, status).await
    };

    let restricted_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LKV Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LKV Workspace", "visibility": "workspace", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Workspace-level knowledge item (project_id = None).
    let ws_item = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "lkv-workspace-note",
            "reason": "Workspace-level note for listKnowledgeVersions.",
            "body": "workspace note body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let ws_k_id = ws_item["knowledge_id"].as_str().unwrap().to_owned();
    let ws_v1_id = ws_item["knowledge_version_id"].as_str().unwrap().to_owned();

    // Multi-version workspace-visible project item covering superseded, active, rejected, draft.
    let v1 = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "spec",
            "title": "lkv-spec-v1",
            "reason": "Initial spec version.",
            "project_id": workspace_project,
            "body": "spec body v1"
        }),
        StatusCode::CREATED,
    )
    .await;
    let spec_k_id = v1["knowledge_id"].as_str().unwrap().to_owned();
    let spec_v1_id = v1["knowledge_version_id"].as_str().unwrap().to_owned();
    let v1_proposed = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/promote"),
        json!({
            "expected_revision": v1["revision"],
            "knowledge_version_id": spec_v1_id,
            "reason": "Submit v1."
        }),
        StatusCode::OK,
    )
    .await;
    let v1_active = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/approve"),
        json!({
            "expected_revision": v1_proposed["revision"],
            "knowledge_version_id": spec_v1_id,
            "reason": "Approve v1."
        }),
        StatusCode::OK,
    )
    .await;
    let v2 = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/versions"),
        json!({
            "expected_revision": v1_active["revision"],
            "title": "lkv-spec-v2",
            "reason": "Revise spec to v2.",
            "body": "spec body v2"
        }),
        StatusCode::CREATED,
    )
    .await;
    let spec_v2_id = v2["knowledge_version_id"].as_str().unwrap().to_owned();
    let v2_proposed = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/promote"),
        json!({
            "expected_revision": v2["revision"],
            "knowledge_version_id": spec_v2_id,
            "reason": "Submit v2."
        }),
        StatusCode::OK,
    )
    .await;
    let v2_active = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/approve"),
        json!({
            "expected_revision": v2_proposed["revision"],
            "knowledge_version_id": spec_v2_id,
            "reason": "Approve v2, superseding v1."
        }),
        StatusCode::OK,
    )
    .await;
    let v3 = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/versions"),
        json!({
            "expected_revision": v2_active["revision"],
            "title": "lkv-spec-v3-rejected",
            "reason": "Revise spec to v3.",
            "body": "spec body v3"
        }),
        StatusCode::CREATED,
    )
    .await;
    let spec_v3_id = v3["knowledge_version_id"].as_str().unwrap().to_owned();
    let v3_proposed = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/promote"),
        json!({
            "expected_revision": v3["revision"],
            "knowledge_version_id": spec_v3_id,
            "reason": "Submit v3."
        }),
        StatusCode::OK,
    )
    .await;
    let v3_rejected = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/reject"),
        json!({
            "expected_revision": v3_proposed["revision"],
            "knowledge_version_id": spec_v3_id,
            "reason": "Reject v3."
        }),
        StatusCode::OK,
    )
    .await;
    let v4 = post_human(
        format!("{prefix}/knowledge/{spec_k_id}/versions"),
        json!({
            "expected_revision": v3_rejected["revision"],
            "title": "lkv-spec-v4-draft",
            "reason": "Draft v4.",
            "body": "spec body v4"
        }),
        StatusCode::CREATED,
    )
    .await;
    let spec_v4_id = v4["knowledge_version_id"].as_str().unwrap().to_owned();

    // Restricted-project knowledge item with two versions.
    let res_v1 = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "runbook",
            "title": "lkv-restricted-v1",
            "reason": "Restricted runbook v1.",
            "project_id": restricted_project,
            "body": "restricted v1 body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let res_k_id = res_v1["knowledge_id"].as_str().unwrap().to_owned();
    let res_v1_id = res_v1["knowledge_version_id"].as_str().unwrap().to_owned();
    let res_v2 = post_human(
        format!("{prefix}/knowledge/{res_k_id}/versions"),
        json!({
            "expected_revision": res_v1["revision"],
            "title": "lkv-restricted-v2",
            "reason": "Restricted runbook v2.",
            "body": "restricted v2 body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let res_v2_id = res_v2["knowledge_version_id"].as_str().unwrap().to_owned();

    // Archived knowledge item (must be concealed as 404).
    let archived_item = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "lkv-archived-note",
            "reason": "Will be archived.",
            "project_id": workspace_project,
            "body": "archived body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let archived_k_id = archived_item["knowledge_id"].as_str().unwrap().to_owned();
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    sqlx::query(
        "UPDATE aw.knowledge_items SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND knowledge_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&archived_k_id).unwrap())
    .execute(admin)
    .await
    .unwrap();

    // Create agent + tokens.
    let agent = post_human(
        format!("{prefix}/agents"),
        json!({ "display_name": "LKV Agent" }),
        StatusCode::CREATED,
    )
    .await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let full_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["workspace.read", "knowledge.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let no_knowledge_token = post_human(
        format!("{prefix}/credentials"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["workspace.read", "tasks.read"] },
            "expires_at": expires
        }),
        StatusCode::CREATED,
    )
    .await["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent_get = |path: &str, token: &str| {
        let url = format!("{}{path}", hub.base);
        let token = token.to_owned();
        async move {
            hub.client
                .get(url)
                .header("X-AW-Version", "1.0")
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
        }
    };

    // Unauthenticated -> 401; missing knowledge.read -> 403 permission_denied.
    let unauth = hub
        .client
        .get(format!(
            "{}{prefix}/knowledge/{spec_k_id}/versions",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let denied = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{spec_k_id}/versions"),
            &no_knowledge_token,
        )
        .await,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(denied["error"]["code"], "permission_denied");

    // Invalid params & malformed path ID -> 400.
    for bad_path in [
        format!("{prefix}/knowledge/not-a-uuid/versions"),
        format!("{prefix}/knowledge/{spec_k_id}/versions?limit=0"),
        format!("{prefix}/knowledge/{spec_k_id}/versions?limit=201"),
        format!("{prefix}/knowledge/{spec_k_id}/versions?page_size=10"),
        format!("{prefix}/knowledge/{spec_k_id}/versions?sort=oldest"),
        format!("{prefix}/knowledge/{spec_k_id}/versions?kind=spec"),
    ] {
        json_at(
            agent_get(&bad_path, &full_token).await,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let bad_cursor = json_at(
        agent_get(
            &format!(
                "{prefix}/knowledge/{spec_k_id}/versions?page_cursor=invalid_cursor_token_1234"
            ),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(bad_cursor["error"]["code"], "cursor_invalid");

    // Workspace-level knowledge item version listing succeeds.
    let ws_page = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{ws_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(ws_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(ws_page["items"][0]["knowledge_version_id"], ws_v1_id);
    assert!(ws_page["next_cursor"].is_null());

    // Multi-version ordering: newest-first [v4 draft, v3 rejected, v2 active, v1 superseded],
    // matching getKnowledgeVersion field-for-field.
    let all_versions = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{spec_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let items = all_versions["items"].as_array().unwrap();
    let expected_ids = vec![
        spec_v4_id.as_str(),
        spec_v3_id.as_str(),
        spec_v2_id.as_str(),
        spec_v1_id.as_str(),
    ];
    let actual_ids: Vec<&str> = items
        .iter()
        .map(|item| item["knowledge_version_id"].as_str().unwrap())
        .collect();
    assert_eq!(actual_ids, expected_ids);
    assert_eq!(items[0]["status"], "draft");
    assert_eq!(items[1]["status"], "rejected");
    assert_eq!(items[2]["status"], "active");
    assert_eq!(items[3]["status"], "superseded");
    assert_eq!(items[3]["replaced_by"], spec_v2_id);
    assert!(all_versions["next_cursor"].is_null());
    for item in items {
        let vid = item["knowledge_version_id"].as_str().unwrap();
        let direct = json_at(
            agent_get(
                &format!("{prefix}/knowledge/{spec_k_id}/versions/{vid}"),
                &full_token,
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(item, &direct);
    }

    // Cursor pagination with limit=1 across all 4 versions.
    let mut paged_ids = Vec::new();
    let mut cursor: Option<String> = None;
    let mut first_cursor = None;
    for _ in 0..4 {
        let path = match &cursor {
            Some(c) => format!("{prefix}/knowledge/{spec_k_id}/versions?limit=1&page_cursor={c}"),
            None => format!("{prefix}/knowledge/{spec_k_id}/versions?limit=1"),
        };
        let page = json_at(agent_get(&path, &full_token).await, StatusCode::OK).await;
        let page_items = page["items"].as_array().unwrap();
        assert_eq!(page_items.len(), 1);
        paged_ids.push(
            page_items[0]["knowledge_version_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if first_cursor.is_none() {
            first_cursor = cursor.clone();
        }
    }
    assert!(cursor.is_none());
    let paged_refs: Vec<&str> = paged_ids.iter().map(String::as_str).collect();
    assert_eq!(paged_refs, expected_ids);

    // Cursor bound to target knowledge_id, limit, and tamper-resistant MAC.
    let c1 = first_cursor.unwrap();
    let wrong_target = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{ws_k_id}/versions?limit=1&page_cursor={c1}"),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(wrong_target["error"]["code"], "cursor_invalid");
    let wrong_limit = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{spec_k_id}/versions?limit=2&page_cursor={c1}"),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(wrong_limit["error"]["code"], "cursor_invalid");
    let mut tampered = c1.clone();
    tampered.pop();
    tampered.push(if c1.ends_with('a') { 'b' } else { 'a' });
    let tampered_res = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{spec_k_id}/versions?limit=1&page_cursor={tampered}"),
            &full_token,
        )
        .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(tampered_res["error"]["code"], "cursor_invalid");

    // Nonexistent and archived items -> 404 not_found.
    let missing_res = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{}/versions", Uuid::new_v4()),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(missing_res["error"]["code"], "not_found");
    let archived_res = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{archived_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(archived_res["error"]["code"], "not_found");

    // D8 A restricted-project 2x2 matrix for listKnowledgeVersions:
    // (a) Owner-only grant -> hidden == nonexistent (404 not_found).
    let owner_only = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(owner_only["error"]["code"], "not_found");

    // (b) Both owner + agent grants -> 200 OK with [res_v2_id, res_v1_id].
    let agent_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["knowledge.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let agent_grant_id = agent_grant["project_grant_id"].as_str().unwrap().to_owned();

    let both_page1 = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions?limit=1"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(both_page1["items"].as_array().unwrap().len(), 1);
    assert_eq!(both_page1["items"][0]["knowledge_version_id"], res_v2_id);
    let res_cursor = both_page1["next_cursor"].as_str().unwrap().to_owned();

    let both_page2 = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions?limit=1&page_cursor={res_cursor}"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(both_page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(both_page2["items"][0]["knowledge_version_id"], res_v1_id);
    assert!(both_page2["next_cursor"].is_null());

    // Structured non-action-list-only grant -> hidden (404 not_found).
    let agent_grant_uuid = Uuid::parse_str(&agent_grant_id).unwrap();
    sqlx::query(
        "UPDATE aw.project_grants SET permission_scope = $3
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .bind(json!({ "scopes": ["knowledge.read"], "task_ids": [] }))
    .execute(admin)
    .await
    .unwrap();
    let structured_hidden = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(structured_hidden["error"]["code"], "not_found");
    // Restore clean flat grant and bump revision -> prior cursor fails with 409 scope_changed.
    sqlx::query(
        "UPDATE aw.project_grants SET permission_scope = $3, revision = revision + 1
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .bind(json!({ "scopes": ["knowledge.read"] }))
    .execute(admin)
    .await
    .unwrap();
    let scope_changed = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions?limit=1&page_cursor={res_cursor}"),
            &full_token,
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(scope_changed["error"]["code"], "scope_changed");

    // (c) Agent-only grant (revoke owner grant) -> hidden (404 not_found).
    let owner_principal: Uuid = sqlx::query_scalar(
        "SELECT owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    let owner_grant_id: Uuid = sqlx::query_scalar(
        "SELECT grant_id FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3 AND revoked_at IS NULL",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&restricted_project).unwrap())
    .bind(owner_principal)
    .fetch_one(admin)
    .await
    .unwrap();
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{owner_grant_id}/revoke"),
        json!({ "expected_revision": "1", "reason": "LKV agent-only matrix cell" }),
        StatusCode::OK,
    )
    .await;
    let agent_only = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(agent_only["error"]["code"], "not_found");

    // (d) Neither grant (revoke agent grant too) -> hidden (404 not_found).
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{agent_grant_id}/revoke"),
        json!({ "expected_revision": "2", "reason": "LKV neither-grant matrix cell" }),
        StatusCode::OK,
    )
    .await;
    let neither = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{res_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(neither["error"]["code"], "not_found");

    // Cross-item replaced_by redaction: hidden restricted -> omitted, visible -> preserved,
    // archived -> omitted.
    let cross_restricted = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LKV Cross Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_src = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "lkv-cross-src",
            "reason": "Source note for cross-item supersession.",
            "project_id": workspace_project,
            "body": "cross source body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let cross_src_k_id = cross_src["knowledge_id"].as_str().unwrap().to_owned();
    let cross_src_v1_id = cross_src["knowledge_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_src_proposed = post_human(
        format!("{prefix}/knowledge/{cross_src_k_id}/promote"),
        json!({
            "expected_revision": cross_src["revision"],
            "knowledge_version_id": cross_src_v1_id,
            "reason": "Promote cross source."
        }),
        StatusCode::OK,
    )
    .await;
    let cross_src_active = post_human(
        format!("{prefix}/knowledge/{cross_src_k_id}/approve"),
        json!({
            "expected_revision": cross_src_proposed["revision"],
            "knowledge_version_id": cross_src_v1_id,
            "reason": "Activate cross source."
        }),
        StatusCode::OK,
    )
    .await;

    let cross_dst = post_human(
        format!("{prefix}/knowledge"),
        json!({
            "kind": "note",
            "title": "lkv-cross-dst-restricted",
            "reason": "Restricted replacement note.",
            "project_id": cross_restricted,
            "body": "cross restricted replacement body"
        }),
        StatusCode::CREATED,
    )
    .await;
    let cross_dst_k_id = cross_dst["knowledge_id"].as_str().unwrap().to_owned();
    let cross_dst_v1_id = cross_dst["knowledge_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_dst_proposed = post_human(
        format!("{prefix}/knowledge/{cross_dst_k_id}/promote"),
        json!({
            "expected_revision": cross_dst["revision"],
            "knowledge_version_id": cross_dst_v1_id,
            "reason": "Promote restricted replacement."
        }),
        StatusCode::OK,
    )
    .await;

    post_human(
        format!("{prefix}/knowledge/{cross_src_k_id}/supersede"),
        json!({
            "expected_revision": cross_src_active["revision"],
            "knowledge_version_id": cross_src_v1_id,
            "replacement_knowledge_id": cross_dst_k_id,
            "replacement_version_id": cross_dst_v1_id,
            "expected_replacement_revision": cross_dst_proposed["revision"],
            "reason": "Supersede with restricted target."
        }),
        StatusCode::OK,
    )
    .await;

    // Without agent grant on cross_restricted, replaced_by is omitted.
    let cross_hidden = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{cross_src_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cross_hidden["items"][0]["status"], "superseded");
    assert!(cross_hidden["items"][0].get("replaced_by").is_none());

    // With active agent grant on cross_restricted, replaced_by is preserved.
    post_human(
        format!("{prefix}/projects/{cross_restricted}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["knowledge.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let cross_visible = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{cross_src_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cross_visible["items"][0]["status"], "superseded");
    assert_eq!(cross_visible["items"][0]["replaced_by"], cross_dst_v1_id);

    // Once the replacement item is archived, replaced_by is omitted again.
    sqlx::query(
        "UPDATE aw.knowledge_items SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND knowledge_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&cross_dst_k_id).unwrap())
    .execute(admin)
    .await
    .unwrap();
    let cross_archived = json_at(
        agent_get(
            &format!("{prefix}/knowledge/{cross_src_k_id}/versions"),
            &full_token,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(cross_archived["items"][0]["status"], "superseded");
    assert!(cross_archived["items"][0].get("replaced_by").is_none());
}

/// Focused Hub/PostgreSQL integration verification for `getArtifact`
/// (`GET /v1/workspaces/{workspace_id}/artifacts/{artifact_id}`).
async fn verify_get_artifact(hub: &Hub, admin: &PgPool, workspace: &str, cookie: &str, csrf: &str) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        let response = hub
            .client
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
            .unwrap();
        json_at(response, status).await
    };
    let human_get = |path: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Cookie", cookie)
            .send()
    };
    let agent_get = |path: &str, token: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token}"))
            .send()
    };

    // Helper: create upload + stage + publish one version via real REST flow.
    let publish_version = |project_id: Option<&str>,
                           folder_id: Option<&str>,
                           artifact_id: Option<&str>,
                           expected_rev: Option<&str>,
                           name: &str,
                           bytes: &'static [u8]| {
        let project_id = project_id.map(str::to_owned);
        let folder_id = folder_id.map(str::to_owned);
        let artifact_id = artifact_id.map(str::to_owned);
        let expected_rev = expected_rev.map(str::to_owned);
        let name = name.to_owned();
        let prefix = prefix.clone();
        async move {
            let mut create_body = json!({
                "name": name,
                "media_type": "text/plain",
                "size_bytes": bytes.len().to_string(),
                "sha256": hex(&Sha256::digest(bytes)),
            });
            if let Some(pid) = project_id {
                create_body["project_id"] = json!(pid);
            }
            if let Some(fid) = folder_id {
                create_body["folder_id"] = json!(fid);
            }
            if let Some(aid) = artifact_id {
                create_body["artifact_id"] = json!(aid);
            }
            if let Some(rev) = expected_rev {
                create_body["expected_artifact_revision"] = json!(rev);
            }
            let upload = post_human(
                format!("{prefix}/artifact-uploads"),
                create_body,
                StatusCode::CREATED,
            )
            .await;
            let upload_id = upload["upload_id"].as_str().unwrap().to_owned();
            let staged = hub
                .client
                .put(format!(
                    "{}{prefix}/artifact-uploads/{upload_id}/content",
                    hub.base
                ))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/octet-stream")
                .header("Origin", ORIGIN)
                .header("Cookie", cookie)
                .header("X-AW-CSRF", csrf)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .body(bytes)
                .send()
                .await
                .unwrap();
            json_at(staged, StatusCode::OK).await;
            post_human(
                format!("{prefix}/artifact-uploads/{upload_id}/publish"),
                json!({}),
                StatusCode::CREATED,
            )
            .await
        }
    };

    let ws_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "GA Workspace", "visibility": "workspace", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let restricted_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "GA Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_folder_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "GA Cross Folder Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Create a distinct member (agent owner) and two bearer tokens: one with artifacts.read, one without.
    let ga_invite = post_human(
        format!("{prefix}/invitations"),
        json!({ "email": "ga-member@example.test", "role": "member" }),
        StatusCode::CREATED,
    )
    .await;
    let ga_accepted = hub
        .client
        .post(format!("{}/v1/auth/invitations/accept", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": ga_invite["invite_secret"],
            "email": "ga-member@example.test",
            "password": PASSWORD,
            "display_name": "GA Member"
        }))
        .send()
        .await
        .unwrap();
    let member_cookie = ga_accepted.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let ga_accepted = json_at(ga_accepted, StatusCode::OK).await;
    let member_csrf = ga_accepted["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let member_id = ga_accepted["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = hub
        .client
        .post(format!("{}{prefix}/agents", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "display_name": "ga-agent" }))
        .send()
        .await
        .unwrap();
    let agent_id = json_at(agent, StatusCode::CREATED).await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let issue_token = |scopes: Value| {
        let agent_id = agent_id.clone();
        let member_cookie = member_cookie.clone();
        let member_csrf = member_csrf.clone();
        let prefix = prefix.clone();
        let expires = expires.clone();
        async move {
            let response = hub
                .client
                .post(format!("{}{prefix}/credentials", hub.base))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/json")
                .header("Origin", ORIGIN)
                .header("Cookie", &member_cookie)
                .header("X-AW-CSRF", &member_csrf)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({
                    "principal_id": agent_id,
                    "authority": { "scopes": scopes },
                    "expires_at": expires
                }))
                .send()
                .await
                .unwrap();
            json_at(response, StatusCode::CREATED).await["token"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let read_token = issue_token(json!(["artifacts.read"])).await;
    let no_read_token = issue_token(json!(["knowledge.read"])).await;

    // 1. Workspace-level artifact read + published vs withdrawn current-version semantics.
    let ws_v1 = publish_version(None, None, None, None, "ws-artifact.txt", b"ws-v1").await;
    let ws_art_id = ws_v1["artifact_id"].as_str().unwrap().to_owned();
    let ws_v1_id = ws_v1["artifact_version_id"].as_str().unwrap().to_owned();
    let ws_v1_rev = ws_v1["revision"].as_str().unwrap().to_owned();

    // Unauthenticated -> 401.
    let unauth = hub
        .client
        .get(format!("{}{prefix}/artifacts/{ws_art_id}", hub.base))
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authenticated without artifacts.read -> 403.
    let forbidden = agent_get(&format!("{prefix}/artifacts/{ws_art_id}"), &no_read_token).await;
    assert_eq!(forbidden.unwrap().status(), StatusCode::FORBIDDEN);

    // Dual auth (Bearer + WebSession cookie) -> 401.
    let dual = hub
        .client
        .get(format!("{}{prefix}/artifacts/{ws_art_id}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Cookie", cookie)
        .header("Authorization", format!("Bearer {read_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dual.status(), StatusCode::UNAUTHORIZED);

    // Unknown query parameters -> 400.
    for bad_qs in ["?foo=bar", "?limit=1", "?page_cursor=abc"] {
        let bad = human_get(&format!("{prefix}/artifacts/{ws_art_id}{bad_qs}"))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }

    // Workspace-level artifact readable by human and agent with artifacts.read.
    let ws_doc = json_at(
        agent_get(&format!("{prefix}/artifacts/{ws_art_id}"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ws_doc["artifact_id"], ws_art_id);
    assert_eq!(ws_doc["revision"], ws_v1_rev);
    assert_eq!(ws_doc["current_version_id"], ws_v1_id);
    assert_eq!(ws_doc["name"], "ws-artifact.txt");
    assert_eq!(ws_doc["status"], "published");
    assert!(ws_doc["owner"]["principal_id"].is_string());
    assert_eq!(ws_doc["owner"]["kind"], "human");
    assert!(ws_doc.get("project_id").is_none());
    assert!(ws_doc["folder_id"].is_null());

    // Publish v2 -> current_version_id advances to v2.
    let ws_v2 = publish_version(
        None,
        None,
        Some(&ws_art_id),
        Some(&ws_v1_rev),
        "ws-artifact.txt",
        b"ws-v2",
    )
    .await;
    let ws_v2_id = ws_v2["artifact_version_id"].as_str().unwrap().to_owned();
    let ws_v2_rev = ws_v2["revision"].as_str().unwrap().to_owned();
    let after_v2 = json_at(
        human_get(&format!("{prefix}/artifacts/{ws_art_id}"))
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_v2["current_version_id"], ws_v2_id);
    assert_eq!(after_v2["revision"], ws_v2_rev);

    // Tombstone v2 -> current_version_id falls back to latest non-withdrawn version (v1).
    let tomb_v2 = post_human(
        format!("{prefix}/artifacts/{ws_art_id}/versions/{ws_v2_id}/tombstone"),
        json!({ "expected_revision": ws_v2_rev, "reason": "Withdraw v2." }),
        StatusCode::OK,
    )
    .await;
    let after_tomb_v2 = json_at(
        human_get(&format!("{prefix}/artifacts/{ws_art_id}"))
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(after_tomb_v2["current_version_id"], ws_v1_id);
    assert_eq!(after_tomb_v2["revision"], tomb_v2["revision"]);

    // Tombstone v1 (last remaining non-withdrawn version) -> 404 not_found.
    post_human(
        format!("{prefix}/artifacts/{ws_art_id}/versions/{ws_v1_id}/tombstone"),
        json!({ "expected_revision": tomb_v2["revision"], "reason": "Withdraw v1." }),
        StatusCode::OK,
    )
    .await;
    let all_withdrawn = json_at(
        human_get(&format!("{prefix}/artifacts/{ws_art_id}"))
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(all_withdrawn["error"]["code"], "not_found");

    // 2. Nonexistent / unpublished (staging-only) / archived artifacts -> 404 not_found.
    let missing_err = json_at(
        human_get(&format!("{prefix}/artifacts/{}", Uuid::new_v4()))
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(missing_err["error"]["code"], "not_found");

    let staging_upload = post_human(
        format!("{prefix}/artifact-uploads"),
        json!({
            "project_id": ws_project,
            "name": "unpublished.txt",
            "media_type": "text/plain",
            "size_bytes": "3",
            "sha256": hex(&Sha256::digest(b"abc"))
        }),
        StatusCode::CREATED,
    )
    .await;
    let staging_upload_id = Uuid::parse_str(staging_upload["upload_id"].as_str().unwrap()).unwrap();
    let unpublished_art_id: Uuid = sqlx::query_scalar(
        "SELECT artifact_id FROM aw.artifact_uploads WHERE workspace_id = $1 AND upload_id = $2",
    )
    .bind(ws_uuid)
    .bind(staging_upload_id)
    .fetch_one(admin)
    .await
    .unwrap();
    let unpublished_err = json_at(
        human_get(&format!("{prefix}/artifacts/{unpublished_art_id}"))
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(unpublished_err["error"]["code"], "not_found");

    let archived_v1 = publish_version(
        Some(&ws_project),
        None,
        None,
        None,
        "to-archive.txt",
        b"archive-me",
    )
    .await;
    let archived_art_id = archived_v1["artifact_id"].as_str().unwrap().to_owned();
    sqlx::query(
        "UPDATE aw.artifacts SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND artifact_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&archived_art_id).unwrap())
    .execute(admin)
    .await
    .unwrap();
    let archived_err = json_at(
        human_get(&format!("{prefix}/artifacts/{archived_art_id}"))
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(archived_err["error"]["code"], "not_found");

    // 3. Restricted project 2x2 grant matrix (neither / owner-only / agent-only / both) + structured grant.
    let restricted_v1 = publish_version(
        Some(&restricted_project),
        None,
        None,
        None,
        "secret-artifact.txt",
        b"restricted-v1",
    )
    .await;
    let restricted_art_id = restricted_v1["artifact_id"].as_str().unwrap().to_owned();
    let restricted_v1_id = restricted_v1["artifact_version_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // (d) Neither grant -> 404.
    let neither = json_at(
        agent_get(
            &format!("{prefix}/artifacts/{restricted_art_id}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(neither["error"]["code"], "not_found");

    // (a) Owner-only grant -> 404.
    let owner_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let owner_grant_id = owner_grant["project_grant_id"].as_str().unwrap().to_owned();
    let owner_only = json_at(
        agent_get(
            &format!("{prefix}/artifacts/{restricted_art_id}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(owner_only["error"]["code"], "not_found");

    // (c) Both owner + agent grants -> 200 OK.
    let agent_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let both_ok = json_at(
        agent_get(
            &format!("{prefix}/artifacts/{restricted_art_id}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(both_ok["artifact_id"], restricted_art_id);
    assert_eq!(both_ok["current_version_id"], restricted_v1_id);
    assert_eq!(both_ok["project_id"], restricted_project);
    assert_eq!(both_ok["status"], "published");

    // (b) Agent-only grant (revoke owner grant) -> 404.
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{owner_grant_id}/revoke"),
        json!({ "expected_revision": owner_grant["revision"], "reason": "Revoke owner grant." }),
        StatusCode::OK,
    )
    .await;
    let agent_only = json_at(
        agent_get(
            &format!("{prefix}/artifacts/{restricted_art_id}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(agent_only["error"]["code"], "not_found");

    // Structured grant rejection -> 404 (even with active owner grant).
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let agent_grant_uuid =
        Uuid::parse_str(agent_grant["project_grant_id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "UPDATE aw.project_grants
         SET permission_scope = '{\"scopes\":[\"artifacts.read\"],\"task_ids\":[]}'::jsonb
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .execute(admin)
    .await
    .unwrap();
    let structured = json_at(
        agent_get(
            &format!("{prefix}/artifacts/{restricted_art_id}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(structured["error"]["code"], "not_found");

    // 4. Linked-field redaction for folder_id (same-project, archived folder, cross-project restricted folder).
    let same_folder = Uuid::new_v4();
    let ws_proj_uuid = Uuid::parse_str(&ws_project).unwrap();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'GA Same Folder')",
    )
    .bind(ws_uuid)
    .bind(same_folder)
    .bind(ws_proj_uuid)
    .execute(admin)
    .await
    .unwrap();
    let folder_art = publish_version(
        Some(&ws_project),
        Some(&same_folder.to_string()),
        None,
        None,
        "foldered.txt",
        b"foldered-v1",
    )
    .await;
    let folder_art_id = folder_art["artifact_id"].as_str().unwrap().to_owned();
    let with_folder = json_at(
        agent_get(&format!("{prefix}/artifacts/{folder_art_id}"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(with_folder["folder_id"], same_folder.to_string());

    // Archived folder -> folder_id redacted to null.
    sqlx::query(
        "UPDATE aw.folders SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(ws_uuid)
    .bind(same_folder)
    .execute(admin)
    .await
    .unwrap();
    let archived_folder = json_at(
        agent_get(&format!("{prefix}/artifacts/{folder_art_id}"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(archived_folder["folder_id"].is_null());

    // Cross-project restricted folder -> redacted without grant, disclosed with both owner + agent grants.
    let cross_folder = Uuid::new_v4();
    let cross_proj_uuid = Uuid::parse_str(&cross_folder_project).unwrap();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'GA Cross Restricted Folder')",
    )
    .bind(ws_uuid)
    .bind(cross_folder)
    .bind(cross_proj_uuid)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE aw.artifacts SET folder_id = $3
         WHERE workspace_id = $1 AND artifact_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&folder_art_id).unwrap())
    .bind(cross_folder)
    .execute(admin)
    .await
    .unwrap();
    let cross_hidden = json_at(
        agent_get(&format!("{prefix}/artifacts/{folder_art_id}"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(cross_hidden["folder_id"].is_null());

    post_human(
        format!("{prefix}/projects/{cross_folder_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    post_human(
        format!("{prefix}/projects/{cross_folder_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let cross_visible = json_at(
        agent_get(&format!("{prefix}/artifacts/{folder_art_id}"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cross_visible["folder_id"], cross_folder.to_string());
}

/// Focused Hub/PostgreSQL integration verification for `listArtifacts`
/// (`GET /v1/workspaces/{workspace_id}/artifacts`).
async fn verify_list_artifacts(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        let response = hub
            .client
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
            .unwrap();
        json_at(response, status).await
    };
    let human_get = |path: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Cookie", cookie)
            .send()
    };
    let agent_get = |path: &str, token: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token}"))
            .send()
    };

    let publish_version =
        |project_id: Option<&str>, folder_id: Option<&str>, name: &str, bytes: &'static [u8]| {
            let project_id = project_id.map(str::to_owned);
            let folder_id = folder_id.map(str::to_owned);
            let name = name.to_owned();
            let prefix = prefix.clone();
            async move {
                let mut create_body = json!({
                    "name": name,
                    "media_type": "text/plain",
                    "size_bytes": bytes.len().to_string(),
                    "sha256": hex(&Sha256::digest(bytes)),
                });
                if let Some(pid) = project_id {
                    create_body["project_id"] = json!(pid);
                }
                if let Some(fid) = folder_id {
                    create_body["folder_id"] = json!(fid);
                }
                let upload = post_human(
                    format!("{prefix}/artifact-uploads"),
                    create_body,
                    StatusCode::CREATED,
                )
                .await;
                let upload_id = upload["upload_id"].as_str().unwrap().to_owned();
                let staged = hub
                    .client
                    .put(format!(
                        "{}{prefix}/artifact-uploads/{upload_id}/content",
                        hub.base
                    ))
                    .header("X-AW-Version", "1.0")
                    .header("Content-Type", "application/octet-stream")
                    .header("Origin", ORIGIN)
                    .header("Cookie", cookie)
                    .header("X-AW-CSRF", csrf)
                    .header("Idempotency-Key", Uuid::new_v4().to_string())
                    .body(bytes)
                    .send()
                    .await
                    .unwrap();
                json_at(staged, StatusCode::OK).await;
                post_human(
                    format!("{prefix}/artifact-uploads/{upload_id}/publish"),
                    json!({}),
                    StatusCode::CREATED,
                )
                .await
            }
        };

    let ws_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LA Workspace", "visibility": "workspace", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let restricted_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LA Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_folder_project = post_human(
        format!("{prefix}/projects"),
        json!({ "name": "LA Cross Folder Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Unique invitee email for listArtifacts verification.
    let la_invite = post_human(
        format!("{prefix}/invitations"),
        json!({ "email": "la-member@example.test", "role": "member" }),
        StatusCode::CREATED,
    )
    .await;
    let la_accepted = hub
        .client
        .post(format!("{}/v1/auth/invitations/accept", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": la_invite["invite_secret"],
            "email": "la-member@example.test",
            "password": PASSWORD,
            "display_name": "LA Member"
        }))
        .send()
        .await
        .unwrap();
    let member_cookie = la_accepted.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let la_accepted = json_at(la_accepted, StatusCode::OK).await;
    let member_csrf = la_accepted["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let member_id = la_accepted["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent = hub
        .client
        .post(format!("{}{prefix}/agents", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "display_name": "la-agent" }))
        .send()
        .await
        .unwrap();
    let agent_id = json_at(agent, StatusCode::CREATED).await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let issue_token = |scopes: Value| {
        let agent_id = agent_id.clone();
        let member_cookie = member_cookie.clone();
        let member_csrf = member_csrf.clone();
        let prefix = prefix.clone();
        let expires = expires.clone();
        async move {
            let response = hub
                .client
                .post(format!("{}{prefix}/credentials", hub.base))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/json")
                .header("Origin", ORIGIN)
                .header("Cookie", &member_cookie)
                .header("X-AW-CSRF", &member_csrf)
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({
                    "principal_id": agent_id,
                    "authority": { "scopes": scopes },
                    "expires_at": expires
                }))
                .send()
                .await
                .unwrap();
            json_at(response, StatusCode::CREATED).await["token"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let read_token = issue_token(json!(["artifacts.read"])).await;
    let read_with_tasks_token = issue_token(json!(["artifacts.read", "tasks.read"])).await;
    let no_read_token = issue_token(json!(["knowledge.read"])).await;

    // 1. Auth & query validation.
    let unauth = hub
        .client
        .get(format!("{}{prefix}/artifacts", hub.base))
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let forbidden = agent_get(&format!("{prefix}/artifacts"), &no_read_token)
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let dual = hub
        .client
        .get(format!("{}{prefix}/artifacts", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Cookie", cookie)
        .header("Authorization", format!("Bearer {read_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dual.status(), StatusCode::UNAUTHORIZED);

    for bad_qs in [
        "?foo=bar",
        "?sort=oldest",
        "?folder_id=00000000-0000-0000-0000-000000000000",
        "?limit=0",
        "?limit=201",
        "?limit=abc",
        "?project_id=not-a-uuid",
        "?task_id=not-a-uuid",
    ] {
        let bad = human_get(&format!("{prefix}/artifacts{bad_qs}"))
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST, "{bad_qs}");
    }

    // 2. Publish 3 visible artifacts in ws_project + 3 hidden ones (unpublished, archived, all-withdrawn).
    let a1 = publish_version(Some(&ws_project), None, "la-first.txt", b"la-1").await;
    let a2 = publish_version(Some(&ws_project), None, "la-second.txt", b"la-2").await;
    let a3 = publish_version(Some(&ws_project), None, "la-third.txt", b"la-3").await;
    let a1_id = a1["artifact_id"].as_str().unwrap().to_owned();
    let a2_id = a2["artifact_id"].as_str().unwrap().to_owned();
    let a3_id = a3["artifact_id"].as_str().unwrap().to_owned();

    // Unpublished (staging-only).
    post_human(
        format!("{prefix}/artifact-uploads"),
        json!({
            "project_id": ws_project,
            "name": "la-unpublished.txt",
            "media_type": "text/plain",
            "size_bytes": "4",
            "sha256": hex(&Sha256::digest(b"stgd"))
        }),
        StatusCode::CREATED,
    )
    .await;

    // Archived artifact.
    let archived = publish_version(Some(&ws_project), None, "la-archived.txt", b"arch").await;
    let archived_id = archived["artifact_id"].as_str().unwrap().to_owned();
    sqlx::query(
        "UPDATE aw.artifacts SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND artifact_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&archived_id).unwrap())
    .execute(admin)
    .await
    .unwrap();

    // All-withdrawn artifact.
    let withdrawn = publish_version(Some(&ws_project), None, "la-withdrawn.txt", b"wdrn").await;
    let withdrawn_id = withdrawn["artifact_id"].as_str().unwrap().to_owned();
    let withdrawn_ver = withdrawn["artifact_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    post_human(
        format!("{prefix}/artifacts/{withdrawn_id}/versions/{withdrawn_ver}/tombstone"),
        json!({ "expected_revision": withdrawn["revision"], "reason": "Withdraw only version." }),
        StatusCode::OK,
    )
    .await;

    // Restricted project artifact (must be excluded before limit/count when unauthorized).
    let restricted = publish_version(
        Some(&restricted_project),
        None,
        "la-restricted.txt",
        b"restr",
    )
    .await;
    let restricted_id = restricted["artifact_id"].as_str().unwrap().to_owned();

    // Multi-item ordering (created_at DESC) + limit=1 pagination on ws_project.
    let p1 = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(p1["items"].as_array().unwrap().len(), 1);
    assert_eq!(p1["items"][0]["artifact_id"], a3_id);
    assert_eq!(
        p1["items"][0]["current_version_id"],
        a3["artifact_version_id"]
    );
    assert_eq!(p1["items"][0]["status"], "published");
    let c1 = p1["next_cursor"].as_str().unwrap().to_owned();

    // Tampered cursor -> 400 cursor_invalid.
    let mut tampered = c1.clone();
    tampered.pop();
    tampered.push(if c1.ends_with('a') { 'b' } else { 'a' });
    let tampered_err = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1&page_cursor={tampered}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(tampered_err["error"]["code"], "cursor_invalid");

    // Replaying cursor with different limit -> 400 cursor_invalid.
    let diff_limit = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=2&page_cursor={c1}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(diff_limit["error"]["code"], "cursor_invalid");

    let p2 = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1&page_cursor={c1}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert_eq!(p2["items"][0]["artifact_id"], a2_id);
    let c2 = p2["next_cursor"].as_str().unwrap().to_owned();

    let p3 = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1&page_cursor={c2}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(p3["items"].as_array().unwrap().len(), 1);
    assert_eq!(p3["items"][0]["artifact_id"], a1_id);
    assert!(p3["next_cursor"].is_null());

    // 3. 2x2 restricted grant matrix + 409 scope_changed.
    // (d) Neither grant -> excluded from workspace-wide list; explicit project_id -> 404.
    let ws_list_hidden = json_at(
        agent_get(&format!("{prefix}/artifacts?limit=200"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(
        !ws_list_hidden["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["artifact_id"] == restricted_id)
    );
    let explicit_hidden = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={restricted_project}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(explicit_hidden["error"]["code"], "not_found");

    // (a) Owner-only grant -> still 404 on explicit filter and excluded from list.
    let owner_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let owner_grant_id = owner_grant["project_grant_id"].as_str().unwrap().to_owned();
    assert_eq!(
        agent_get(
            &format!("{prefix}/artifacts?project_id={restricted_project}"),
            &read_token,
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );

    // (c) Both owner + agent grants -> visible in both filtered and workspace-wide list!
    let agent_grant = post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let both_filtered = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={restricted_project}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(both_filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(both_filtered["items"][0]["artifact_id"], restricted_id);

    // Grab a workspace-wide cursor while restricted_project is granted, then revoke owner grant -> 409 scope_changed!
    let ws_page1 = json_at(
        agent_get(&format!("{prefix}/artifacts?limit=1"), &read_token)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let ws_cursor = ws_page1["next_cursor"].as_str().unwrap().to_owned();

    // (b) Agent-only grant (revoke owner grant) -> 404 on explicit filter, and 409 scope_changed on cursor replay.
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants/{owner_grant_id}/revoke"),
        json!({ "expected_revision": owner_grant["revision"], "reason": "Revoke owner grant." }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        agent_get(
            &format!("{prefix}/artifacts?project_id={restricted_project}"),
            &read_token,
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    let scope_err = json_at(
        agent_get(
            &format!("{prefix}/artifacts?limit=1&page_cursor={ws_cursor}"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(scope_err["error"]["code"], "scope_changed");

    // Structured grant rejection -> still 404 even with owner grant restored.
    post_human(
        format!("{prefix}/projects/{restricted_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let agent_grant_uuid =
        Uuid::parse_str(agent_grant["project_grant_id"].as_str().unwrap()).unwrap();
    sqlx::query(
        "UPDATE aw.project_grants
         SET permission_scope = '{\"scopes\":[\"artifacts.read\"],\"task_ids\":[]}'::jsonb
         WHERE workspace_id = $1 AND grant_id = $2",
    )
    .bind(ws_uuid)
    .bind(agent_grant_uuid)
    .execute(admin)
    .await
    .unwrap();
    assert_eq!(
        agent_get(
            &format!("{prefix}/artifacts?project_id={restricted_project}"),
            &read_token,
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );

    // 4. task_id filter: authorized task returns only linked artifact; missing tasks.read or hidden task -> 404.
    let ws_task = post_human(
        format!("{prefix}/tasks"),
        json!({
            "project_id": ws_project,
            "title": "LA Filter Task",
            "description": "Task for artifact list filtering.",
            "priority": 0,
            "acceptance_criteria": ["filters by task_id"]
        }),
        StatusCode::CREATED,
    )
    .await;
    let ws_task_id = ws_task["task_id"].as_str().unwrap().to_owned();
    sqlx::query(
        "INSERT INTO aw.task_artifacts (workspace_id, task_id, artifact_version_id, relation)
         VALUES ($1, $2, $3, 'output')",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&ws_task_id).unwrap())
    .bind(Uuid::parse_str(a2["artifact_version_id"].as_str().unwrap()).unwrap())
    .execute(admin)
    .await
    .unwrap();

    // Agent without tasks.read cannot use task_id filter -> 404 (no task existence disclosure).
    assert_eq!(
        agent_get(
            &format!("{prefix}/artifacts?task_id={ws_task_id}"),
            &read_token,
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );

    // Agent with artifacts.read + tasks.read gets exactly the linked artifact a2.
    let by_task = json_at(
        agent_get(
            &format!("{prefix}/artifacts?task_id={ws_task_id}"),
            &read_with_tasks_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(by_task["items"].as_array().unwrap().len(), 1);
    assert_eq!(by_task["items"][0]["artifact_id"], a2_id);

    // 5. folder_id redaction on listed items (same-project, archived, cross-project restricted).
    let same_folder = Uuid::new_v4();
    let ws_proj_uuid = Uuid::parse_str(&ws_project).unwrap();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'LA Same Folder')",
    )
    .bind(ws_uuid)
    .bind(same_folder)
    .bind(ws_proj_uuid)
    .execute(admin)
    .await
    .unwrap();
    let folder_art = publish_version(
        Some(&ws_project),
        Some(&same_folder.to_string()),
        "la-foldered.txt",
        b"fld",
    )
    .await;
    let folder_art_id = folder_art["artifact_id"].as_str().unwrap().to_owned();
    let list_same = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(list_same["items"][0]["artifact_id"], folder_art_id);
    assert_eq!(list_same["items"][0]["folder_id"], same_folder.to_string());

    // Archived folder -> redacted to null.
    sqlx::query(
        "UPDATE aw.folders SET archived_at = clock_timestamp()
         WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(ws_uuid)
    .bind(same_folder)
    .execute(admin)
    .await
    .unwrap();
    let list_archived_folder = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        list_archived_folder["items"][0]["artifact_id"],
        folder_art_id
    );
    assert!(list_archived_folder["items"][0]["folder_id"].is_null());

    // Cross-project restricted folder -> redacted without grant, disclosed with both owner + agent grants.
    let cross_folder = Uuid::new_v4();
    let cross_proj_uuid = Uuid::parse_str(&cross_folder_project).unwrap();
    sqlx::query(
        "INSERT INTO aw.folders (workspace_id, folder_id, project_id, name)
         VALUES ($1, $2, $3, 'LA Cross Restricted Folder')",
    )
    .bind(ws_uuid)
    .bind(cross_folder)
    .bind(cross_proj_uuid)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE aw.artifacts SET folder_id = $3
         WHERE workspace_id = $1 AND artifact_id = $2",
    )
    .bind(ws_uuid)
    .bind(Uuid::parse_str(&folder_art_id).unwrap())
    .bind(cross_folder)
    .execute(admin)
    .await
    .unwrap();
    let list_cross_hidden = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(list_cross_hidden["items"][0]["folder_id"].is_null());

    post_human(
        format!("{prefix}/projects/{cross_folder_project}/grants"),
        json!({
            "principal_id": member_id,
            "authority": { "scopes": ["projects.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    post_human(
        format!("{prefix}/projects/{cross_folder_project}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.read"] }
        }),
        StatusCode::CREATED,
    )
    .await;
    let list_cross_visible = json_at(
        agent_get(
            &format!("{prefix}/artifacts?project_id={ws_project}&limit=1"),
            &read_token,
        )
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        list_cross_visible["items"][0]["folder_id"],
        cross_folder.to_string()
    );
}

async fn verify_list_folders(hub: &Hub, admin: &PgPool, workspace: &str, cookie: &str, csrf: &str) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let post_human = |path: String, body: Value, status: StatusCode| async move {
        mutate(hub, cookie, csrf, &path, body, status).await
    };
    let get = |path: String, token: Option<String>, status: StatusCode| async move {
        let request = hub
            .client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0");
        let request = match token {
            Some(token) => request.header("Authorization", format!("Bearer {token}")),
            None => request.header("Cookie", cookie),
        };
        json_at(request.send().await.unwrap(), status).await
    };

    let mut projects = Vec::new();
    for (name, visibility) in [
        ("LF Open", "workspace"),
        ("LF Restricted", "restricted"),
        ("LF Archived", "workspace"),
    ] {
        let created = post_human(
            format!("{prefix}/projects"),
            json!({ "name": name, "visibility": visibility, "review_policy": {} }),
            StatusCode::CREATED,
        )
        .await;
        projects.push(created["project_id"].as_str().unwrap().to_owned());
    }
    let [open, restricted, gone] = [&projects[0], &projects[1], &projects[2]];

    let invite = post_human(
        format!("{prefix}/invitations"),
        json!({ "email": "lf-member@example.test", "role": "member" }),
        StatusCode::CREATED,
    )
    .await;
    let accepted = hub
        .client
        .post(format!("{}/v1/auth/invitations/accept", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": invite["invite_secret"],
            "email": "lf-member@example.test",
            "password": PASSWORD,
            "display_name": "LF Member"
        }))
        .send()
        .await
        .unwrap();
    let member_cookie = accepted.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let accepted = json_at(accepted, StatusCode::OK).await;
    let member_csrf = accepted["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let member_id = accepted["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent_id = mutate(
        hub,
        &member_cookie,
        &member_csrf,
        &format!("{prefix}/agents"),
        json!({ "display_name": "lf-agent" }),
        StatusCode::CREATED,
    )
    .await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for scopes in [json!(["artifacts.read"]), json!(["knowledge.read"])] {
        let token = mutate(
            hub,
            &member_cookie,
            &member_csrf,
            &format!("{prefix}/credentials"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
            StatusCode::CREATED,
        )
        .await;
        tokens.push(token["token"].as_str().unwrap().to_owned());
    }
    let agent = Some(tokens[0].clone());

    // Seed rows with fixed creation times, older than any folder left by earlier
    // checks and with a cross-project parent that the write route refuses.
    let ids: [Uuid; 6] = std::array::from_fn(|_| Uuid::new_v4());
    let [root, hidden, child, loose, archived, in_gone] = ids;
    let uuid = |value: &str| Uuid::parse_str(value).unwrap();
    for (id, project, parent, name, day) in [
        (root, Some(uuid(open)), None, "lf-root", 6),
        (hidden, Some(uuid(restricted)), Some(root), "lf-hidden", 5),
        (child, Some(uuid(open)), Some(hidden), "lf-child", 4),
        (loose, None, Some(root), "lf-loose", 3),
        (archived, Some(uuid(open)), None, "lf-archived", 2),
        (in_gone, Some(uuid(gone)), None, "lf-gone", 1),
    ] {
        sqlx::query(
            "INSERT INTO aw.folders
                 (workspace_id, folder_id, project_id, parent_folder_id, name, created_at)
             VALUES ($1, $2, $3, $4, $5, make_timestamptz(2001, 1, $6, 0, 0, 0, 'UTC'))",
        )
        .bind(ws_uuid)
        .bind(id)
        .bind(project)
        .bind(parent)
        .bind(name)
        .bind(day)
        .execute(admin)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1")
        .bind(archived)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("UPDATE aw.projects SET archived_at = clock_timestamp() WHERE project_id = $1")
        .bind(uuid(gone))
        .execute(admin)
        .await
        .unwrap();

    let seeded = |page: &Value| -> Vec<(String, Value)> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["name"].as_str().unwrap().starts_with("lf-"))
            .map(|item| {
                (
                    item["name"].as_str().unwrap().to_owned(),
                    item["parent_folder_id"].clone(),
                )
            })
            .collect()
    };
    let row = |name: &str, parent: Option<Uuid>| {
        (name.to_owned(), json!(parent.map(|id| id.to_string())))
    };
    let all = format!("{prefix}/folders?limit=200");

    let forbidden = get(all.clone(), Some(tokens[1].clone()), StatusCode::FORBIDDEN).await;
    assert_eq!(forbidden["error"]["code"], "permission_denied");
    for bad in ["?sort=oldest", "?task_id=x", "?project_id=nope", "?limit=0"] {
        get(
            format!("{prefix}/folders{bad}"),
            None,
            StatusCode::BAD_REQUEST,
        )
        .await;
    }

    // Without a grant the restricted folder is absent and so is every reference to it.
    let before = get(all.clone(), agent.clone(), StatusCode::OK).await;
    assert_eq!(
        seeded(&before),
        vec![
            row("lf-root", None),
            row("lf-child", None),
            row("lf-loose", Some(root)),
        ]
    );
    assert!(!before.to_string().contains(&hidden.to_string()));
    let loose_item = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["folder_id"] == loose.to_string())
        .unwrap();
    assert!(loose_item.get("project_id").is_none());
    assert_eq!(loose_item["revision"], "1");
    assert_eq!(loose_item["created_at"], "2001-01-03T00:00:00.000000Z");
    for unreadable in [
        restricted.to_string(),
        gone.to_string(),
        Uuid::new_v4().to_string(),
    ] {
        let missing = get(
            format!("{prefix}/folders?project_id={unreadable}"),
            agent.clone(),
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(missing["error"]["code"], "not_found");
    }

    // Unfiltered pages are full until the last one: hidden rows are excluded
    // before LIMIT, so a page never comes back short to betray them.
    let mut walked = Vec::new();
    let mut path = format!("{prefix}/folders?limit=1");
    loop {
        let page = get(path, agent.clone(), StatusCode::OK).await;
        let items = page["items"].as_array().unwrap();
        walked.extend(items.iter().cloned());
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        assert_eq!(items.len(), 1);
        path = format!("{prefix}/folders?limit=1&page_cursor={next}");
    }
    assert_eq!(json!(walked), before["items"]);

    // Keyset pagination over the filtered project never counts hidden rows.
    let filtered = format!("{prefix}/folders?project_id={open}&limit=1");
    let first = get(filtered.clone(), agent.clone(), StatusCode::OK).await;
    assert_eq!(seeded(&first), vec![row("lf-root", None)]);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let second = get(
        format!("{filtered}&page_cursor={cursor}"),
        agent.clone(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(seeded(&second), vec![row("lf-child", None)]);
    assert!(second["next_cursor"].is_null());

    // Both the agent and its owner need the grant.
    for (principal, both) in [(&member_id, false), (&agent_id, true)] {
        post_human(
            format!("{prefix}/projects/{restricted}/grants"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": ["artifacts.read"] }
            }),
            StatusCode::CREATED,
        )
        .await;
        let listed = get(all.clone(), agent.clone(), StatusCode::OK).await;
        assert_eq!(listed.to_string().contains(&hidden.to_string()), both);
    }
    let after = get(all.clone(), agent.clone(), StatusCode::OK).await;
    assert_eq!(
        seeded(&after),
        vec![
            row("lf-root", None),
            row("lf-hidden", Some(root)),
            row("lf-child", Some(hidden)),
            row("lf-loose", Some(root)),
        ]
    );
    // A parent in another readable project stays visible under a project filter.
    let cross = get(
        format!("{prefix}/folders?project_id={open}"),
        agent.clone(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        seeded(&cross),
        vec![row("lf-root", None), row("lf-child", Some(hidden))]
    );

    // The new grants changed authority, so the earlier cursor is stale.
    let stale = get(
        format!("{filtered}&page_cursor={cursor}"),
        agent.clone(),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale["error"]["code"], "scope_changed");

    // An archived parent is not disclosed either.
    sqlx::query("UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1")
        .bind(root)
        .execute(admin)
        .await
        .unwrap();
    let orphaned = get(all, agent, StatusCode::OK).await;
    assert!(!orphaned.to_string().contains(&root.to_string()));
}

async fn verify_create_folder(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let human = |path: String, body: Value| async move {
        mutate(hub, cookie, csrf, &path, body, StatusCode::CREATED).await
    };
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let mut projects = Vec::new();
    for (name, visibility) in [
        ("CF Open", "workspace"),
        ("CF Other", "workspace"),
        ("CF Restricted", "restricted"),
        ("CF Archived", "workspace"),
    ] {
        let created = human(
            format!("{prefix}/projects"),
            json!({ "name": name, "visibility": visibility, "review_policy": {} }),
        )
        .await;
        projects.push(text(&created["project_id"]));
    }
    let [open, other, restricted, gone] = [&projects[0], &projects[1], &projects[2], &projects[3]];
    let agent = human(
        format!("{prefix}/agents"),
        json!({ "display_name": "cf-agent" }),
    )
    .await;
    let agent_id = text(&agent["agent_id"]);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for scopes in [
        json!(["artifacts.write", "artifacts.read"]),
        json!(["artifacts.read"]),
        json!(["artifacts.write"]),
    ] {
        let token = human(
            format!("{prefix}/credentials"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
        )
        .await;
        tokens.push(text(&token["token"]));
    }
    let [full, reader, writer] = [&tokens[0], &tokens[1], &tokens[2]];

    let url = format!("{}{prefix}/folders", hub.base);
    let send = |token: &str, key: Uuid, body: String| {
        hub.client
            .post(&url)
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key.to_string())
            .body(body)
            .send()
    };
    let post = |token: &str, body: Value, status: StatusCode| {
        let request = send(token, Uuid::new_v4(), body.to_string());
        async move { json_at(request.await.unwrap(), status).await }
    };
    let listed = || async {
        let response = hub
            .client
            .get(format!("{url}?limit=200"))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {full}"))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM aw.folders WHERE workspace_id = $1")
            .bind(ws_uuid)
            .fetch_one(admin)
            .await
            .unwrap()
    };

    // Project and workspace scope, each with a child. The exact body is listed.
    let mut made = Vec::new();
    for project in [Some(open), None] {
        let mut parent: Option<String> = None;
        for name in ["cf-root", "cf-child"] {
            let mut body = json!({ "name": name });
            if let Some(project) = project {
                body["project_id"] = json!(project);
            }
            if let Some(parent) = &parent {
                body["parent_folder_id"] = json!(parent);
            }
            let folder = post(full, body, StatusCode::CREATED).await;
            let mut expected = json!({
                "folder_id": folder["folder_id"],
                "name": name,
                "revision": "1",
                "created_at": folder["created_at"],
                "parent_folder_id": parent
            });
            if let Some(project) = project {
                expected["project_id"] = json!(project);
            }
            assert_eq!(folder, expected);
            assert!(listed().await.contains(&folder));
            let id = text(&folder["folder_id"]);
            let recorded: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                   (SELECT count(*) FROM aw.outbox_events
                    WHERE workspace_id = $1 AND aggregate_type = 'folder' AND aggregate_id = $2
                      AND event_type = 'folder.changed' AND aggregate_version = 1
                      AND payload = '{\"change\": \"created\"}'::jsonb
                      AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.audit_records
                    WHERE workspace_id = $1 AND target_type = 'folder' AND target_id = $2
                      AND action = 'artifacts.write' AND result = 'succeeded'
                      AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.workspace_objects
                    WHERE workspace_id = $1 AND object_type = 'folder' AND object_id = $2
                      AND project_id IS NOT DISTINCT FROM $3)",
            )
            .bind(ws_uuid)
            .bind(Uuid::parse_str(&id).unwrap())
            .bind(project.map(|id| Uuid::parse_str(id).unwrap()))
            .fetch_one(admin)
            .await
            .unwrap();
            assert_eq!(recorded, (1, 1, 1));
            made.push(id.clone());
            parent = Some(id);
        }
    }
    let [in_open, loose] = [&made[0], &made[2]];

    // A retry returns the first folder; the key is bound to its body.
    let key = Uuid::new_v4();
    let wanted = json!({ "name": "cf-retry", "project_id": open, "parent_folder_id": in_open });
    let first = send(full, key, wanted.to_string()).await.unwrap();
    assert!(first.headers().get("idempotent-replay").is_none());
    let first = json_at(first, StatusCode::CREATED).await;
    let before = count().await;
    let again = send(full, key, wanted.to_string()).await.unwrap();
    assert_eq!(again.headers()["idempotent-replay"], "true");
    assert_eq!(json_at(again, StatusCode::CREATED).await, first);
    let reused = send(full, key, json!({ "name": "cf-retry" }).to_string());
    let reused = json_at(reused.await.unwrap(), StatusCode::CONFLICT).await;
    assert_eq!(reused["error"]["code"], "idempotency_conflict");
    // The same principal without the write scope gets no receipt.
    let refused = send(reader, key, wanted.to_string());
    let refused = json_at(refused.await.unwrap(), StatusCode::FORBIDDEN).await;
    assert_eq!(refused["error"]["code"], "permission_denied");
    assert_eq!(count().await, before);

    // References that do not resolve all fail the same way.
    let in_restricted = human(
        format!("{prefix}/folders"),
        json!({ "name": "cf-hidden", "project_id": restricted }),
    )
    .await;
    let hidden = text(&in_restricted["folder_id"]);
    let archived = post(
        full,
        json!({ "name": "cf-archived", "project_id": open }),
        StatusCode::CREATED,
    )
    .await;
    let archived = text(&archived["folder_id"]);
    for (sql, id) in [
        (
            "UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1",
            &archived,
        ),
        (
            "UPDATE aw.projects SET archived_at = clock_timestamp() WHERE project_id = $1",
            gone,
        ),
    ] {
        sqlx::query(sql)
            .bind(Uuid::parse_str(id).unwrap())
            .execute(admin)
            .await
            .unwrap();
    }
    let unknown = Uuid::new_v4().to_string();
    let before = count().await;
    let mut failures = Vec::new();
    for (token, project, parent) in [
        (full, Some(&unknown), None),
        (full, Some(gone), None),
        (full, Some(restricted), None),
        (full, Some(restricted), Some(&hidden)),
        (full, Some(open), Some(&unknown)),
        (full, Some(open), Some(&archived)),
        (full, Some(open), Some(&hidden)),
        (full, Some(open), Some(loose)),
        (full, Some(other), Some(in_open)),
        (full, None, Some(&unknown)),
        (full, None, Some(&hidden)),
        (full, None, Some(in_open)),
        // A parent must be readable, which takes the read scope.
        (writer, Some(open), Some(in_open)),
        (writer, None, Some(loose)),
    ] {
        let mut body = json!({ "name": "cf-refused" });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        if let Some(parent) = parent {
            body["parent_folder_id"] = json!(parent);
        }
        let mut failed = post(token, body, StatusCode::UNPROCESSABLE_ENTITY).await;
        failed["error"]
            .as_object_mut()
            .unwrap()
            .remove("request_id")
            .unwrap();
        assert_eq!(failed["error"]["code"], "invalid_reference");
        failures.push(failed);
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);

    // A missing scope is refused before any reference is looked at.
    for body in [
        json!({ "name": "cf-refused" }),
        json!({ "name": "cf-refused", "project_id": open }),
        json!({ "name": "cf-refused", "project_id": restricted }),
        json!({ "name": "cf-refused", "project_id": unknown }),
    ] {
        let denied = post(reader, body, StatusCode::FORBIDDEN).await;
        assert_eq!(denied["error"]["code"], "permission_denied");
    }

    for bad in [
        String::new(),
        "{".to_owned(),
        "null".to_owned(),
        r#"["cf-bad"]"#.to_owned(),
        r#"{"name":"cf-bad","name":"cf-bad"}"#.to_owned(),
        json!({}).to_string(),
        json!({ "name": "" }).to_string(),
        json!({ "name": 1 }).to_string(),
        json!({ "name": null }).to_string(),
        json!({ "name": "x".repeat(201) }).to_string(),
        json!({ "name": "cf\u{0}bad" }).to_string(),
        json!({ "name": "cf-bad", "color": "red" }).to_string(),
        json!({ "name": "cf-bad", "project_id": null }).to_string(),
        json!({ "name": "cf-bad", "project_id": "nope" }).to_string(),
        json!({ "name": "cf-bad", "project_id": open.replace('-', "") }).to_string(),
        json!({ "name": "cf-bad", "parent_folder_id": null }).to_string(),
        json!({ "name": "cf-bad", "parent_folder_id": format!("urn:uuid:{in_open}") }).to_string(),
    ] {
        let response = send(full, Uuid::new_v4(), bad.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        let failed = json_at(response, StatusCode::BAD_REQUEST).await;
        assert_eq!(failed["error"]["code"], "invalid_request", "{bad}");
    }

    // The browser path needs the exact origin and the CSRF proof, and every
    // caller needs a key and a JSON body.
    let browser = |origin: &'static str, proof: String, key: Option<Uuid>, media: &'static str| {
        let mut request = hub
            .client
            .post(&url)
            .header("X-AW-Version", "1.0")
            .header("Content-Type", media)
            .header("Origin", origin)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", proof);
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key.to_string());
        }
        request
            .body(json!({ "name": "cf-browser" }).to_string())
            .send()
    };
    let json_media = "application/json";
    let key = Some(Uuid::new_v4());
    for (request, status, code) in [
        (
            browser(
                "https://evil.example.test",
                csrf.to_owned(),
                key,
                json_media,
            ),
            StatusCode::FORBIDDEN,
            "origin_rejected",
        ),
        (
            browser(ORIGIN, "0".repeat(64), key, json_media),
            StatusCode::FORBIDDEN,
            "csrf_failed",
        ),
        (
            browser(ORIGIN, csrf.to_owned(), None, json_media),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        ),
        (
            browser(ORIGIN, csrf.to_owned(), key, "text/plain"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type_unsupported",
        ),
    ] {
        let failed = json_at(request.await.unwrap(), status).await;
        assert_eq!(failed["error"]["code"], code);
    }
    assert_eq!(count().await, before);

    // The length limit counts characters, and writing a root needs no read scope.
    let long = "\u{1F4C1}".repeat(200);
    for project in [None, Some(open)] {
        let mut body = json!({ "name": long });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        let folder = post(writer, body, StatusCode::CREATED).await;
        assert_eq!(folder["name"], long);
    }

    // The owner created the restricted project and so manages it; the agent needs
    // its own grant. A refusal leaves the key free, and a retry stops working once
    // the grant is gone.
    let key = Uuid::new_v4();
    let wanted =
        json!({ "name": "cf-granted", "project_id": restricted, "parent_folder_id": hidden })
            .to_string();
    let early = send(full, key, wanted.clone()).await.unwrap();
    json_at(early, StatusCode::UNPROCESSABLE_ENTITY).await;
    human(
        format!("{prefix}/projects/{restricted}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.write", "artifacts.read"] }
        }),
    )
    .await;
    let granted = send(full, key, wanted.clone()).await.unwrap();
    let granted = json_at(granted, StatusCode::CREATED).await;
    assert_eq!(granted["parent_folder_id"], hidden);
    let retried = send(full, key, wanted.clone()).await.unwrap();
    assert_eq!(json_at(retried, StatusCode::CREATED).await, granted);
    sqlx::query(
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
         WHERE project_id = $1 AND principal_id = $2",
    )
    .bind(Uuid::parse_str(restricted).unwrap())
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .execute(admin)
    .await
    .unwrap();
    let revoked = send(full, key, wanted).await.unwrap();
    let revoked = json_at(revoked, StatusCode::NOT_FOUND).await;
    assert_eq!(revoked["error"]["code"], "not_found");

    // A parent archived while the request waits for the workspace clock is refused.
    let before = count().await;
    let mut archive = admin.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
        .bind(ws_uuid)
        .execute(&mut *archive)
        .await
        .unwrap();
    let raced = post(
        full,
        json!({ "name": "cf-raced", "parent_folder_id": loose }),
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    let finish = async {
        let waiting = async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM pg_stat_activity
                     WHERE wait_event_type = 'Lock' AND query LIKE '%aw.workspace_clocks%')",
                )
                .fetch_one(admin)
                .await
                .unwrap();
                if blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), waiting).await.unwrap();
        sqlx::query("UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1")
            .bind(Uuid::parse_str(loose).unwrap())
            .execute(&mut *archive)
            .await
            .unwrap();
        archive.commit().await.unwrap();
    };
    let (raced, ()) = tokio::join!(raced, finish);
    assert_eq!(raced["error"]["code"], "invalid_reference");
    assert_eq!(count().await, before);
}

async fn verify_update_folder(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let uuid = |id: &str| Uuid::parse_str(id).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let human = |path: String, body: Value| async move {
        mutate(hub, cookie, csrf, &path, body, StatusCode::CREATED).await
    };
    let mut projects = Vec::new();
    for (name, visibility) in [
        ("UF Open", "workspace"),
        ("UF Other", "workspace"),
        ("UF Restricted", "restricted"),
        ("UF Archived", "workspace"),
    ] {
        let created = human(
            format!("{prefix}/projects"),
            json!({ "name": name, "visibility": visibility, "review_policy": {} }),
        )
        .await;
        projects.push(text(&created["project_id"]));
    }
    let [open, other, restricted, gone] = [&projects[0], &projects[1], &projects[2], &projects[3]];
    let agent = human(
        format!("{prefix}/agents"),
        json!({ "display_name": "uf-agent" }),
    )
    .await;
    let agent_id = text(&agent["agent_id"]);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for scopes in [
        json!(["artifacts.write", "artifacts.read"]),
        json!(["artifacts.read"]),
        json!(["artifacts.write"]),
    ] {
        let token = human(
            format!("{prefix}/credentials"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
        )
        .await;
        tokens.push(text(&token["token"]));
    }
    let [full, reader, writer] = [&tokens[0], &tokens[1], &tokens[2]];

    let folder = |name: &'static str, project: Option<&String>, parent: Option<&String>| {
        let mut body = json!({ "name": name });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        if let Some(parent) = parent {
            body["parent_folder_id"] = json!(parent);
        }
        let created = human(format!("{prefix}/folders"), body);
        async move { text(&created.await["folder_id"]) }
    };
    let send = |token: &str, id: &str, key: Uuid, body: String| {
        hub.client
            .patch(format!("{}{prefix}/folders/{id}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key.to_string())
            .body(body)
            .send()
    };
    let edit = |token: &str, id: &str, body: Value, status: StatusCode| {
        let request = send(token, id, Uuid::new_v4(), body.to_string());
        async move { json_at(request.await.unwrap(), status).await }
    };
    let listed = || async {
        let response = hub
            .client
            .get(format!("{}{prefix}/folders?limit=200", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {full}"))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    // Every folder row and event, so a refused edit can be shown to change nothing.
    let state = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT concat(
                (SELECT string_agg(f::text, ';' ORDER BY f.folder_id)
                 FROM aw.folders f WHERE f.workspace_id = $1),
                (SELECT count(*) FROM aw.outbox_events WHERE workspace_id = $1),
                (SELECT count(*) FROM aw.operations WHERE workspace_id = $1))",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let archive = |sql: &'static str, id: String| async move {
        sqlx::query(sql)
            .bind(uuid(&id))
            .execute(admin)
            .await
            .unwrap();
    };
    let archive_folder =
        "UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1";
    let archive_project =
        "UPDATE aw.projects SET archived_at = clock_timestamp() WHERE project_id = $1";

    // Rename and move in both scopes. The subtree and its artifacts stay attached.
    for project in [Some(open), None] {
        let top = folder("uf-top", project, None).await;
        let moved = folder("uf-moved", project, None).await;
        let child = folder("uf-child", project, Some(&moved)).await;
        let artifact = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.artifacts (workspace_id, artifact_id, project_id, folder_id,
                created_by_principal_id, name, created_at)
             VALUES ($1, $2, $3, $4, $5, 'uf-artifact', clock_timestamp())",
        )
        .bind(ws_uuid)
        .bind(artifact)
        .bind(project.map(|id| uuid(id)))
        .bind(uuid(&moved))
        .bind(uuid(&agent_id))
        .execute(admin)
        .await
        .unwrap();
        let original = listed()
            .await
            .into_iter()
            .find(|item| item["folder_id"] == json!(moved))
            .unwrap();
        for (version, change, name, parent) in [
            ("2", json!({ "name": "uf-renamed" }), "uf-renamed", None),
            (
                "3",
                json!({ "parent_folder_id": top }),
                "uf-renamed",
                Some(&top),
            ),
            ("4", json!({ "name": "uf-again" }), "uf-again", Some(&top)),
            // An edit that names no field is valid and still counts as a revision.
            ("5", json!({}), "uf-again", Some(&top)),
            (
                "6",
                json!({ "name": "uf-root", "parent_folder_id": null }),
                "uf-root",
                None,
            ),
        ] {
            let number: i64 = version.parse().unwrap();
            let mut body = change;
            body["expected_revision"] = json!((number - 1).to_string());
            let changed = edit(full, &moved, body, StatusCode::OK).await;
            let mut expected = original.clone();
            expected["name"] = json!(name);
            expected["revision"] = json!(version);
            expected["parent_folder_id"] = json!(parent);
            assert_eq!(changed, expected);
            let items = listed().await;
            assert!(items.contains(&changed));
            assert!(items.iter().any(|item| item["folder_id"] == json!(child)
                && item["parent_folder_id"] == json!(moved)
                && item["revision"] == "1"));
            let recorded: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                   (SELECT count(*) FROM aw.outbox_events
                    WHERE workspace_id = $1 AND aggregate_type = 'folder' AND aggregate_id = $2
                      AND event_type = 'folder.changed' AND aggregate_version = $4
                      AND payload = '{\"change\": \"updated\"}'::jsonb
                      AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.audit_records
                    WHERE workspace_id = $1 AND target_type = 'folder' AND target_id = $2
                      AND target_version = $4 AND action = 'artifacts.write'
                      AND result = 'succeeded' AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.artifacts
                    WHERE workspace_id = $1 AND artifact_id = $5 AND folder_id = $2
                      AND revision = 1 AND project_id IS NOT DISTINCT FROM $3)",
            )
            .bind(ws_uuid)
            .bind(uuid(&moved))
            .bind(project.map(|id| uuid(id)))
            .bind(number)
            .bind(artifact)
            .fetch_one(admin)
            .await
            .unwrap();
            assert_eq!(recorded, (1, 1, 1));
        }
    }

    // A folder cannot go below itself, also when the path runs through an archived one.
    let top = folder("uf-cycle", Some(open), None).await;
    let middle = folder("uf-middle", Some(open), Some(&top)).await;
    let leaf = folder("uf-leaf", Some(open), Some(&middle)).await;
    let before = state().await;
    let cycles = |parents: Vec<String>| {
        let top = top.clone();
        async move {
            for parent in parents {
                let failed = edit(
                    full,
                    &top,
                    json!({ "expected_revision": "1", "name": "uf-no", "parent_folder_id": parent }),
                    StatusCode::CONFLICT,
                )
                .await;
                assert_eq!(failed["error"]["code"], "dependency_cycle");
            }
        }
    };
    cycles(vec![top.clone(), middle.clone(), leaf.clone()]).await;
    assert_eq!(state().await, before);
    archive(archive_folder, middle.clone()).await;
    cycles(vec![leaf.clone()]).await;
    // The archived parent is reported as absent, as in the list, and the link stays.
    let renamed = edit(
        full,
        &leaf,
        json!({ "expected_revision": "1", "name": "uf-kept" }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(renamed["parent_folder_id"], Value::Null);
    let link = "SELECT parent_folder_id FROM aw.folders WHERE folder_id = $1";
    let kept: Option<Uuid> = sqlx::query_scalar(link)
        .bind(uuid(&leaf))
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(kept, Some(uuid(&middle)));

    // A stale revision is refused before the parent is looked at.
    let unknown = Uuid::new_v4().to_string();
    let before = state().await;
    for body in [
        json!({ "expected_revision": "1", "name": "uf-stale" }),
        json!({ "expected_revision": "3", "name": "uf-stale" }),
        json!({ "expected_revision": "1", "parent_folder_id": unknown }),
        json!({ "expected_revision": "1", "parent_folder_id": leaf }),
    ] {
        let failed = edit(full, &leaf, body, StatusCode::CONFLICT).await;
        assert_eq!(failed["error"]["code"], "revision_conflict");
    }
    assert_eq!(state().await, before);

    // Parents that do not resolve all fail the same way.
    let in_open = folder("uf-in-open", Some(open), None).await;
    let loose = folder("uf-loose", None, None).await;
    let in_other = folder("uf-in-other", Some(other), None).await;
    let hidden = folder("uf-hidden", Some(restricted), None).await;
    let hidden_child = folder("uf-hidden-child", Some(restricted), None).await;
    let in_gone = folder("uf-in-gone", Some(gone), None).await;
    let archived = folder("uf-archived", Some(open), None).await;
    archive(archive_folder, archived.clone()).await;
    archive(archive_project, gone.clone()).await;
    let before = state().await;
    let bare = |mut failed: Value| {
        failed["error"]
            .as_object_mut()
            .unwrap()
            .remove("request_id")
            .unwrap();
        failed
    };
    let mut failures = Vec::new();
    for (token, id, parent) in [
        (full, &in_open, &unknown),
        (full, &in_open, &archived),
        (full, &in_open, &hidden),
        (full, &in_open, &in_gone),
        // Another scope is refused even where the caller may write to both.
        (full, &in_open, &in_other),
        (full, &in_open, &loose),
        (full, &loose, &in_open),
        (full, &loose, &hidden),
        // A parent must be readable, which takes the read scope.
        (writer, &in_open, &top),
        (writer, &loose, &unknown),
    ] {
        let body = json!({ "expected_revision": "1", "parent_folder_id": parent });
        failures.push(bare(
            edit(token, id, body, StatusCode::UNPROCESSABLE_ENTITY).await,
        ));
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "invalid_reference");

    // So do folders that do not resolve, whatever else is wrong with the request.
    let mut failures = Vec::new();
    for id in [&unknown, &archived, &hidden, &in_gone] {
        for body in [
            json!({ "expected_revision": "1", "name": "uf-refused" }),
            json!({ "expected_revision": "9", "name": "uf-refused" }),
            json!({ "expected_revision": "1", "parent_folder_id": id }),
            json!({ "expected_revision": "1", "parent_folder_id": in_open }),
        ] {
            failures.push(bare(edit(full, id, body, StatusCode::NOT_FOUND).await));
        }
        // A missing scope is refused before the folder is looked at.
        let body = json!({ "expected_revision": "1", "name": "uf-refused" });
        let denied = edit(reader, id, body, StatusCode::FORBIDDEN).await;
        assert_eq!(denied["error"]["code"], "permission_denied");
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "not_found");

    for bad in [
        String::new(),
        "null".to_owned(),
        r#"["1"]"#.to_owned(),
        r#"{"expected_revision":"1","expected_revision":"1"}"#.to_owned(),
        json!({ "name": "uf-bad" }).to_string(),
        json!({ "expected_revision": 1 }).to_string(),
        json!({ "expected_revision": null }).to_string(),
        json!({ "expected_revision": "0" }).to_string(),
        json!({ "expected_revision": "01" }).to_string(),
        json!({ "expected_revision": "+1" }).to_string(),
        json!({ "expected_revision": "9223372036854775808" }).to_string(),
        json!({ "expected_revision": "1", "name": null }).to_string(),
        json!({ "expected_revision": "1", "name": "" }).to_string(),
        json!({ "expected_revision": "1", "name": "x".repeat(201) }).to_string(),
        json!({ "expected_revision": "1", "name": "uf\u{0}bad" }).to_string(),
        json!({ "expected_revision": "1", "parent_folder_id": "nope" }).to_string(),
        json!({ "expected_revision": "1", "parent_folder_id": top.replace('-', "") }).to_string(),
        json!({ "expected_revision": "1", "project_id": other }).to_string(),
    ] {
        let response = send(full, &in_open, Uuid::new_v4(), bad.clone()).await;
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        let failed = json_at(response, StatusCode::BAD_REQUEST).await;
        assert_eq!(failed["error"]["code"], "invalid_request", "{bad}");
    }

    // The browser path needs the CSRF proof.
    let browser = |proof: String| {
        hub.client
            .patch(format!("{}{prefix}/folders/{loose}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", proof)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "expected_revision": "1", "name": "uf-browser" }))
            .send()
    };
    let failed = browser("0".repeat(64)).await.unwrap();
    let failed = json_at(failed, StatusCode::FORBIDDEN).await;
    assert_eq!(failed["error"]["code"], "csrf_failed");
    assert_eq!(state().await, before);
    let changed = json_at(browser(csrf.to_owned()).await.unwrap(), StatusCode::OK).await;
    assert_eq!(changed["name"], "uf-browser");

    // A retry returns the first result, and the key is bound to its body and folder.
    let nested = folder("uf-nested", Some(open), Some(&in_open)).await;
    let key = Uuid::new_v4();
    let wanted = json!({ "expected_revision": "1", "name": "uf-retry" }).to_string();
    let first = send(full, &nested, key, wanted.clone()).await.unwrap();
    assert!(first.headers().get("idempotent-replay").is_none());
    let first = json_at(first, StatusCode::OK).await;
    assert_eq!(first["parent_folder_id"], json!(in_open));
    let before = state().await;
    let again = send(full, &nested, key, wanted.clone()).await.unwrap();
    assert_eq!(again.headers()["idempotent-replay"], "true");
    assert_eq!(json_at(again, StatusCode::OK).await, first);
    // Without the read scope the parent is reported as absent, also on a retry.
    let blind = send(writer, &nested, key, wanted.clone()).await.unwrap();
    let mut unseen = first.clone();
    unseen["parent_folder_id"] = Value::Null;
    assert_eq!(json_at(blind, StatusCode::OK).await, unseen);
    let refused = send(reader, &nested, key, wanted.clone()).await.unwrap();
    let refused = json_at(refused, StatusCode::FORBIDDEN).await;
    assert_eq!(refused["error"]["code"], "permission_denied");
    let to_root = json!({ "expected_revision": "1", "name": "uf-retry", "parent_folder_id": null });
    for (id, body) in [(&in_open, wanted), (&nested, to_root.to_string())] {
        let reused = send(full, id, key, body).await.unwrap();
        let reused = json_at(reused, StatusCode::CONFLICT).await;
        assert_eq!(reused["error"]["code"], "idempotency_conflict");
    }
    assert_eq!(state().await, before);
    // A caller without the read scope may still rename, and the link stays.
    let blind = edit(
        writer,
        &nested,
        json!({ "expected_revision": "2", "name": "uf-blind" }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(blind["parent_folder_id"], Value::Null);
    let kept: Option<Uuid> = sqlx::query_scalar(link)
        .bind(uuid(&nested))
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(kept, Some(uuid(&in_open)));

    // In a restricted project the agent needs its own grant. A refusal leaves the
    // key free, and a retry stops working once the grant is gone.
    let key = Uuid::new_v4();
    let wanted = json!({ "expected_revision": "1", "parent_folder_id": hidden }).to_string();
    let early = send(full, &hidden_child, key, wanted.clone()).await;
    json_at(early.unwrap(), StatusCode::NOT_FOUND).await;
    human(
        format!("{prefix}/projects/{restricted}/grants"),
        json!({
            "principal_id": agent_id,
            "authority": { "scopes": ["artifacts.write", "artifacts.read"] }
        }),
    )
    .await;
    // The grant opens the project, and still no folder moves in or out of it.
    for (id, parent) in [(&in_open, &hidden), (&hidden_child, &in_open)] {
        let body = json!({ "expected_revision": "1", "parent_folder_id": parent });
        let failed = edit(full, id, body, StatusCode::UNPROCESSABLE_ENTITY).await;
        assert_eq!(failed["error"]["code"], "invalid_reference");
    }
    let granted = send(full, &hidden_child, key, wanted.clone()).await;
    let granted = json_at(granted.unwrap(), StatusCode::OK).await;
    assert_eq!(granted["parent_folder_id"], json!(hidden));
    assert_eq!(granted["project_id"], json!(restricted));
    sqlx::query(
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
         WHERE project_id = $1 AND principal_id = $2",
    )
    .bind(uuid(restricted))
    .bind(uuid(&agent_id))
    .execute(admin)
    .await
    .unwrap();
    let revoked = send(full, &hidden_child, key, wanted).await.unwrap();
    let revoked = json_at(revoked, StatusCode::NOT_FOUND).await;
    assert_eq!(revoked["error"]["code"], "not_found");

    // Requests that wait for the workspace clock together are decided one by one.
    let hold = || async {
        let mut held = admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
            .bind(ws_uuid)
            .execute(&mut *held)
            .await
            .unwrap();
        held
    };
    let queued = |wanted: i64| async move {
        let waiting = async {
            loop {
                let blocked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE wait_event_type = 'Lock' AND query LIKE '%aw.workspace_clocks%'",
                )
                .fetch_one(admin)
                .await
                .unwrap();
                if blocked >= wanted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), waiting).await.unwrap();
    };
    let left = folder("uf-left", Some(open), None).await;
    let right = folder("uf-right", Some(open), None).await;
    let same = folder("uf-same", Some(open), None).await;
    for (one, two, code) in [
        // Each move is fine alone; both together would close a loop.
        (
            (&left, json!({ "parent_folder_id": right })),
            (&right, json!({ "parent_folder_id": left })),
            "dependency_cycle",
        ),
        (
            (&same, json!({ "name": "uf-one" })),
            (&same, json!({ "name": "uf-two" })),
            "revision_conflict",
        ),
    ] {
        let held = hold().await;
        let race = |(id, mut body): (&String, Value)| {
            body["expected_revision"] = json!("1");
            let request = send(full, id, Uuid::new_v4(), body.to_string());
            async move {
                let response = request.await.unwrap();
                let status = response.status();
                (status, json_at(response, status).await)
            }
        };
        let release = async {
            queued(2).await;
            held.commit().await.unwrap();
        };
        let (one, two, ()) = tokio::join!(race(one), race(two), release);
        let (won, lost) = if one.0 == StatusCode::OK {
            (one, two)
        } else {
            (two, one)
        };
        assert_eq!(won.0, StatusCode::OK, "{}", won.1);
        assert_eq!(won.1["revision"], "2");
        assert_eq!(lost.0, StatusCode::CONFLICT, "{}", lost.1);
        assert_eq!(lost.1["error"]["code"], code);
    }

    // A parent or folder archived while the request waits is refused.
    for (target, status, code) in [
        (
            &in_open,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_reference",
        ),
        (&same, StatusCode::NOT_FOUND, "not_found"),
    ] {
        let mut held = hold().await;
        let raced = edit(
            full,
            &same,
            json!({ "expected_revision": "2", "parent_folder_id": in_open }),
            status,
        );
        let finish = async {
            queued(1).await;
            sqlx::query(archive_folder)
                .bind(uuid(target))
                .execute(&mut *held)
                .await
                .unwrap();
            held.commit().await.unwrap();
        };
        let (raced, ()) = tokio::join!(raced, finish);
        assert_eq!(raced["error"]["code"], code);
    }
}

async fn verify_upload_readback(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let project = mutate(
        hub,
        cookie,
        csrf,
        &format!("{prefix}/projects"),
        json!({ "name": "UR Restricted", "visibility": "restricted", "review_policy": {} }),
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_id: String = sqlx::query_scalar(
        "SELECT principal_id::text FROM aw.principals p
         JOIN aw.human_users u USING (user_id)
         WHERE p.workspace_id = $1 AND u.login_key = 'owner@example.test'",
    )
    .bind(Uuid::parse_str(workspace).unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    let agent_id = mutate(
        hub,
        cookie,
        csrf,
        &format!("{prefix}/agents"),
        json!({ "display_name": "ur-agent" }),
        StatusCode::CREATED,
    )
    .await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    for principal in [&owner_id, &agent_id] {
        mutate(
            hub,
            cookie,
            csrf,
            &format!("{prefix}/projects/{project}/grants"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": ["artifacts.write", "artifacts.read"] }
            }),
            StatusCode::CREATED,
        )
        .await;
    }
    let mut tokens = Vec::new();
    for scopes in [
        json!(["artifacts.write"]),
        json!(["artifacts.write"]),
        json!(["artifacts.read"]),
    ] {
        let token = mutate(
            hub,
            cookie,
            csrf,
            &format!("{prefix}/credentials"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
            StatusCode::CREATED,
        )
        .await;
        tokens.push(token["token"].as_str().unwrap().to_owned());
    }

    let get = |upload: String, token: Option<String>, status: StatusCode| {
        let prefix = prefix.clone();
        async move {
            let request = hub
                .client
                .get(format!("{}{prefix}/artifact-uploads/{upload}", hub.base))
                .header("X-AW-Version", "1.0");
            let request = match token {
                Some(token) => request.header("Authorization", format!("Bearer {token}")),
                None => request.header("Cookie", cookie),
            };
            json_at(request.send().await.unwrap(), status).await
        }
    };
    let creator = Some(tokens[0].clone());
    let sha = hex(&Sha256::digest(b"body"));
    let intent = |name: &'static str| {
        let prefix = prefix.clone();
        let project = project.clone();
        let sha = sha.clone();
        let token = tokens[0].clone();
        async move {
            let response = hub
                .client
                .post(format!("{}{prefix}/artifact-uploads", hub.base))
                .header("X-AW-Version", "1.0")
                .header("Authorization", format!("Bearer {token}"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({
                    "project_id": project,
                    "name": name,
                    "media_type": "text/plain",
                    "size_bytes": "4",
                    "sha256": sha
                }))
                .send()
                .await
                .unwrap();
            json_at(response, StatusCode::CREATED).await["upload_id"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let stage = |upload: String, bytes: &'static [u8], status: StatusCode| {
        let prefix = prefix.clone();
        let token = tokens[0].clone();
        async move {
            let response = hub
                .client
                .put(format!(
                    "{}{prefix}/artifact-uploads/{upload}/content",
                    hub.base
                ))
                .header("X-AW-Version", "1.0")
                .header("Content-Type", "application/octet-stream")
                .header("Authorization", format!("Bearer {token}"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .body(bytes)
                .send()
                .await
                .unwrap();
            json_at(response, status).await
        }
    };

    let upload = intent("ur-main.txt").await;
    let pending = get(upload.clone(), creator.clone(), StatusCode::OK).await;
    assert_eq!(pending["upload_id"], upload);
    assert_eq!(pending["status"], "awaiting_bytes");
    assert_eq!(pending["expected_size_bytes"], "4");
    assert_eq!(pending["expected_sha256"], sha);
    assert_eq!(pending.as_object().unwrap().len(), 5);

    // Private to the exact credential: not another token of the same agent, not
    // even the workspace owner who holds a grant on the project.
    for other in [Some(tokens[1].clone()), None] {
        let hidden = get(upload.clone(), other, StatusCode::NOT_FOUND).await;
        assert_eq!(hidden["error"]["code"], "not_found");
    }
    get(
        Uuid::new_v4().to_string(),
        creator.clone(),
        StatusCode::NOT_FOUND,
    )
    .await;
    let denied = get(
        upload.clone(),
        Some(tokens[2].clone()),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(denied["error"]["code"], "permission_denied");

    stage(upload.clone(), b"body", StatusCode::OK).await;
    let staged = get(upload.clone(), creator.clone(), StatusCode::OK).await;
    assert_eq!(staged["status"], "staged");

    let response = hub
        .client
        .post(format!(
            "{}{prefix}/artifact-uploads/{upload}/publish",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {}", tokens[0]))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    json_at(response, StatusCode::CREATED).await;
    let published = get(upload.clone(), creator.clone(), StatusCode::OK).await;
    assert_eq!(published["status"], "published");
    // Expiry applies only to unfinished uploads.
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET created_at = clock_timestamp() - interval '2 days',
             expires_at = clock_timestamp() - interval '1 day',
             finished_at = clock_timestamp()
         WHERE upload_id = $1",
    )
    .bind(Uuid::parse_str(&upload).unwrap())
    .execute(admin)
    .await
    .unwrap();
    let published = get(upload.clone(), creator.clone(), StatusCode::OK).await;
    assert_eq!(published["status"], "published");

    let broken = intent("ur-broken.txt").await;
    stage(broken.clone(), b"nope", StatusCode::UNPROCESSABLE_ENTITY).await;
    let failed = get(broken, creator.clone(), StatusCode::OK).await;
    assert_eq!(failed["status"], "failed");

    let stale = intent("ur-stale.txt").await;
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET created_at = clock_timestamp() - interval '2 days',
             expires_at = clock_timestamp() - interval '1 day'
         WHERE upload_id = $1",
    )
    .bind(Uuid::parse_str(&stale).unwrap())
    .execute(admin)
    .await
    .unwrap();
    let expired = get(stale, creator.clone(), StatusCode::OK).await;
    assert_eq!(expired["status"], "expired");

    // A browser session reads its own intent; the agent does not see it.
    let own = mutate(
        hub,
        cookie,
        csrf,
        &format!("{prefix}/artifact-uploads"),
        json!({
            "project_id": project,
            "name": "ur-browser.txt",
            "media_type": "text/plain",
            "size_bytes": "4",
            "sha256": sha
        }),
        StatusCode::CREATED,
    )
    .await["upload_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let browser = get(own.clone(), None, StatusCode::OK).await;
    assert_eq!(browser["status"], "awaiting_bytes");
    get(own.clone(), creator.clone(), StatusCode::NOT_FOUND).await;

    // A second sign-in of the same user is a different credential.
    let login = hub
        .client
        .post(format!("{}/v1/auth/login", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Origin", ORIGIN)
        .json(&json!({ "email": "owner@example.test", "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    let second = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    json_at(login, StatusCode::OK).await;
    assert_ne!(second, cookie);
    let response = hub
        .client
        .get(format!("{}{prefix}/artifact-uploads/{own}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Cookie", second)
        .send()
        .await
        .unwrap();
    let hidden = json_at(response, StatusCode::NOT_FOUND).await;
    assert_eq!(hidden["error"]["code"], "not_found");

    // Losing the grant hides the upload from its own creator.
    sqlx::query(
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
         WHERE project_id = $1 AND principal_id = $2",
    )
    .bind(Uuid::parse_str(&project).unwrap())
    .bind(Uuid::parse_str(&agent_id).unwrap())
    .execute(admin)
    .await
    .unwrap();
    get(upload, creator, StatusCode::NOT_FOUND).await;
}

async fn verify_archive_folder(
    hub: &Hub,
    admin: &PgPool,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let uuid = |id: &str| Uuid::parse_str(id).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let human = |path: String, body: Value| async move {
        mutate(hub, cookie, csrf, &path, body, StatusCode::CREATED).await
    };
    let mut projects = Vec::new();
    for (name, visibility) in [
        ("AF Open", "workspace"),
        ("AF Restricted", "restricted"),
        ("AF Archived", "workspace"),
    ] {
        let created = human(
            format!("{prefix}/projects"),
            json!({ "name": name, "visibility": visibility, "review_policy": {} }),
        )
        .await;
        projects.push(text(&created["project_id"]));
    }
    let [open, restricted, gone] = [&projects[0], &projects[1], &projects[2]];
    let owner_id: String = sqlx::query_scalar(
        "SELECT principal_id::text FROM aw.principals p
         JOIN aw.human_users u USING (user_id)
         WHERE p.workspace_id = $1 AND u.login_key = 'owner@example.test'",
    )
    .bind(ws_uuid)
    .fetch_one(admin)
    .await
    .unwrap();
    let agent = human(
        format!("{prefix}/agents"),
        json!({ "display_name": "af-agent" }),
    )
    .await;
    let agent_id = text(&agent["agent_id"]);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for (principal, scopes) in [
        (&owner_id, json!(["artifacts.delete", "artifacts.read"])),
        (&owner_id, json!(["artifacts.delete"])),
        (&owner_id, json!(["artifacts.write", "artifacts.read"])),
        (&agent_id, json!(["artifacts.write", "artifacts.read"])),
    ] {
        let token = human(
            format!("{prefix}/credentials"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
        )
        .await;
        tokens.push(text(&token["token"]));
    }
    let [full, blind, editor, writer] = [&tokens[0], &tokens[1], &tokens[2], &tokens[3]];

    let folder = |name: &'static str, project: Option<&String>, parent: Option<&String>| {
        let mut body = json!({ "name": name });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        if let Some(parent) = parent {
            body["parent_folder_id"] = json!(parent);
        }
        let created = human(format!("{prefix}/folders"), body);
        async move { text(&created.await["folder_id"]) }
    };
    let call = |method: reqwest::Method, token: &str, path: String, key: Uuid, body: String| {
        hub.client
            .request(method, format!("{}{prefix}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key.to_string())
            .body(body)
            .send()
    };
    let send = |token: &str, id: &str, key: Uuid, body: String| {
        let path = format!("/folders/{id}/archive");
        call(reqwest::Method::POST, token, path, key, body)
    };
    let at = |revision: &str| json!({ "expected_revision": revision, "reason": "af-reason" });
    let archive = |token: &str, id: &str, revision: &str, status: StatusCode| {
        let request = send(token, id, Uuid::new_v4(), at(revision).to_string());
        async move { json_at(request.await.unwrap(), status).await }
    };
    let sha = hex(&Sha256::digest(b"body"));
    let intent = |folder: &str| {
        json!({
            "project_id": open,
            "folder_id": folder,
            "name": "af-file.txt",
            "media_type": "text/plain",
            "size_bytes": "4",
            "sha256": sha
        })
        .to_string()
    };
    let upload = |folder: &str| {
        let request = call(
            reqwest::Method::POST,
            writer,
            "/artifact-uploads".to_owned(),
            Uuid::new_v4(),
            intent(folder),
        );
        async move {
            let made = json_at(request.await.unwrap(), StatusCode::CREATED).await;
            text(&made["upload_id"])
        }
    };
    let stage = |upload: String| {
        let request = hub
            .client
            .put(format!(
                "{}{prefix}/artifact-uploads/{upload}/content",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/octet-stream")
            .header("Authorization", format!("Bearer {writer}"))
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body("body")
            .send();
        async move { json_at(request.await.unwrap(), StatusCode::OK).await }
    };
    let publish = |upload: &str| {
        call(
            reqwest::Method::POST,
            writer,
            format!("/artifact-uploads/{upload}/publish"),
            Uuid::new_v4(),
            "{}".to_owned(),
        )
    };
    let listed = || async {
        let response = hub
            .client
            .get(format!("{}{prefix}/folders?limit=200", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {full}"))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::OK).await["items"]
            .as_array()
            .unwrap()
            .clone()
    };
    // Everything a refused request could have touched.
    let state = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT concat(
                (SELECT string_agg(f::text, ';' ORDER BY f.folder_id)
                 FROM aw.folders f WHERE f.workspace_id = $1),
                (SELECT string_agg(a::text, ';' ORDER BY a.artifact_id)
                 FROM aw.artifacts a WHERE a.workspace_id = $1),
                (SELECT string_agg(o::text, ';' ORDER BY o.object_id)
                 FROM aw.workspace_objects o WHERE o.workspace_id = $1),
                (SELECT count(*) FROM aw.artifact_versions WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.artifact_uploads WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.outbox_events WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.operations WHERE workspace_id = $1))",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let run = |sql: &'static str, id: String| async move {
        sqlx::query(sql)
            .bind(uuid(&id))
            .execute(admin)
            .await
            .unwrap();
    };
    let close_folder = "UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1";
    let open_folder = "UPDATE aw.folders SET archived_at = NULL WHERE folder_id = $1";
    let close_artifacts =
        "UPDATE aw.artifacts SET archived_at = clock_timestamp() WHERE folder_id = $1";
    let open_artifacts = "UPDATE aw.artifacts SET archived_at = NULL WHERE folder_id = $1";
    let bare = |mut failed: Value| {
        failed["error"]
            .as_object_mut()
            .unwrap()
            .remove("request_id")
            .unwrap();
        failed
    };

    // An empty folder is archived in both scopes. The child goes first, and once it is
    // archived it no longer holds the parent.
    for project in [Some(open), None] {
        let top = folder("af-top", project, None).await;
        let child = folder("af-child", project, Some(&top)).await;
        let before = state().await;
        let refused = archive(full, &top, "1", StatusCode::CONFLICT).await;
        assert_eq!(refused["error"]["code"], "invalid_transition");
        assert_eq!(state().await, before);
        for id in [&child, &top] {
            let mut expected = listed()
                .await
                .into_iter()
                .find(|item| item["folder_id"] == json!(id))
                .unwrap();
            let archived = archive(full, id, "1", StatusCode::OK).await;
            expected["revision"] = json!("2");
            expected["archived_at"] = archived["archived_at"].clone();
            assert!(archived["archived_at"].is_string());
            assert_eq!(archived, expected);
            assert!(
                listed()
                    .await
                    .iter()
                    .all(|item| item["folder_id"] != json!(id))
            );
            let recorded: (i64, i64, i64) = sqlx::query_as(
                "SELECT
                   (SELECT count(*) FROM aw.outbox_events
                    WHERE workspace_id = $1 AND aggregate_type = 'folder' AND aggregate_id = $2
                      AND event_type = 'folder.changed' AND aggregate_version = 2
                      AND payload = '{\"change\": \"updated\"}'::jsonb
                      AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.audit_records
                    WHERE workspace_id = $1 AND target_type = 'folder' AND target_id = $2
                      AND target_version = 2 AND action = 'artifacts.delete'
                      AND result = 'succeeded' AND reason = 'af-reason'
                      AND project_id IS NOT DISTINCT FROM $3),
                   (SELECT count(*) FROM aw.folders f
                    JOIN aw.workspace_objects o
                      ON o.workspace_id = f.workspace_id AND o.object_id = f.folder_id
                     AND o.object_type = 'folder' AND o.archived_at = f.archived_at
                    WHERE f.workspace_id = $1 AND f.folder_id = $2 AND f.revision = 2)",
            )
            .bind(ws_uuid)
            .bind(uuid(id))
            .bind(project.map(|id| uuid(id)))
            .fetch_one(admin)
            .await
            .unwrap();
            assert_eq!(recorded, (1, 1, 1));
        }
    }

    // Whatever is inside, the refusal is the same and names nothing.
    let with_child = folder("af-with-child", Some(open), None).await;
    folder("af-inner", Some(open), Some(&with_child)).await;
    let with_intent = folder("af-with-intent", Some(open), None).await;
    upload(&with_intent).await;
    let with_file = folder("af-with-file", Some(open), None).await;
    let published = upload(&with_file).await;
    stage(published.clone()).await;
    json_at(publish(&published).await.unwrap(), StatusCode::CREATED).await;
    // Rows the caller has no way to see: they belong to a project hidden from it.
    let with_hidden_child = folder("af-with-hidden-child", Some(open), None).await;
    let with_hidden_file = folder("af-with-hidden-file", Some(open), None).await;
    let hidden = folder("af-hidden", Some(restricted), None).await;
    let hidden_empty = folder("af-hidden-empty", Some(restricted), None).await;
    let hidden_done = folder("af-hidden-done", Some(restricted), None).await;
    let in_gone = folder("af-in-gone", Some(gone), None).await;
    sqlx::query("UPDATE aw.folders SET parent_folder_id = $2 WHERE folder_id = $1")
        .bind(uuid(&hidden))
        .bind(uuid(&with_hidden_child))
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO aw.artifacts (workspace_id, artifact_id, project_id, folder_id,
            created_by_principal_id, name, created_at)
         VALUES ($1, $2, $3, $4, $5, 'af-hidden.txt', clock_timestamp())",
    )
    .bind(ws_uuid)
    .bind(Uuid::new_v4())
    .bind(uuid(restricted))
    .bind(uuid(&with_hidden_file))
    .bind(uuid(&agent_id))
    .execute(admin)
    .await
    .unwrap();
    let hidden_key = Uuid::new_v4();
    let done = send(full, &hidden_done, hidden_key, at("1").to_string()).await;
    json_at(done.unwrap(), StatusCode::OK).await;
    for sql in [
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp() WHERE project_id = $1",
        "UPDATE aw.projects SET archived_at = clock_timestamp() WHERE project_id = $1",
    ] {
        let project = if sql.contains("grants") {
            restricted
        } else {
            gone
        };
        run(sql, project.clone()).await;
    }
    // Once the project is hidden, so is the first result.
    let lost = send(full, &hidden_done, hidden_key, at("1").to_string()).await;
    json_at(lost.unwrap(), StatusCode::NOT_FOUND).await;
    let before = state().await;
    let mut failures = Vec::new();
    for id in [
        &with_child,
        &with_intent,
        &with_file,
        &with_hidden_child,
        &with_hidden_file,
    ] {
        for token in [full, blind] {
            failures.push(bare(archive(token, id, "1", StatusCode::CONFLICT).await));
        }
        // A stale revision is refused before the folder is looked into.
        for revision in ["2", "9"] {
            let stale = archive(full, id, revision, StatusCode::CONFLICT).await;
            assert_eq!(stale["error"]["code"], "revision_conflict");
        }
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "invalid_transition");
    assert_eq!(failures[0]["error"]["details"], Value::Null);

    // Folders that do not resolve are one failure, whatever they hold.
    let empty = folder("af-empty", Some(open), None).await;
    let closed = folder("af-closed", Some(open), None).await;
    let after_setup = state().await;
    assert_ne!(after_setup, before);
    archive(full, &closed, "1", StatusCode::OK).await;
    let before = state().await;
    let unknown = Uuid::new_v4().to_string();
    let mut failures = Vec::new();
    for id in [&unknown, &closed, &hidden, &hidden_empty, &in_gone] {
        for revision in ["1", "2", "9"] {
            failures.push(bare(
                archive(full, id, revision, StatusCode::NOT_FOUND).await,
            ));
        }
        // A missing permission is refused before the folder is looked at.
        for token in [editor, writer] {
            let denied = archive(token, id, "1", StatusCode::FORBIDDEN).await;
            assert_eq!(denied["error"]["code"], "permission_denied");
        }
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "not_found");
    let stale = archive(full, &empty, "2", StatusCode::CONFLICT).await;
    assert_eq!(stale["error"]["code"], "revision_conflict");

    for bad in [
        String::new(),
        "null".to_owned(),
        r#"["1","af"]"#.to_owned(),
        r#"{"expected_revision":"1","reason":"af","reason":"af"}"#.to_owned(),
        json!({ "expected_revision": "1" }).to_string(),
        json!({ "reason": "af" }).to_string(),
        json!({ "expected_revision": 1, "reason": "af" }).to_string(),
        json!({ "expected_revision": "0", "reason": "af" }).to_string(),
        json!({ "expected_revision": "01", "reason": "af" }).to_string(),
        json!({ "expected_revision": "1", "reason": null }).to_string(),
        json!({ "expected_revision": "1", "reason": "" }).to_string(),
        json!({ "expected_revision": "1", "reason": "x".repeat(1001) }).to_string(),
        json!({ "expected_revision": "1", "reason": "af", "force": true }).to_string(),
    ] {
        let response = send(full, &empty, Uuid::new_v4(), bad.clone()).await;
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        let failed = json_at(response, StatusCode::BAD_REQUEST).await;
        assert_eq!(failed["error"]["code"], "invalid_request", "{bad}");
    }

    // The browser path needs the CSRF proof.
    let browser = |proof: String| {
        hub.client
            .post(format!("{}{prefix}/folders/{empty}/archive", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", proof)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&at("1"))
            .send()
    };
    let failed = browser("0".repeat(64)).await.unwrap();
    let failed = json_at(failed, StatusCode::FORBIDDEN).await;
    assert_eq!(failed["error"]["code"], "csrf_failed");
    assert_eq!(state().await, before);
    let archived = json_at(browser(csrf.to_owned()).await.unwrap(), StatusCode::OK).await;
    assert_eq!(archived["folder_id"], json!(empty));

    // An archived child folder and an archived artifact do not hold the folder. The
    // refusal left the key free, and a retry returns the first result.
    let outer = folder("af-outer", Some(open), None).await;
    let nested = folder("af-nested", Some(open), Some(&outer)).await;
    let inner = folder("af-nested-inner", Some(open), Some(&nested)).await;
    let staged = upload(&nested).await;
    stage(staged.clone()).await;
    let key = Uuid::new_v4();
    let wanted = at("1").to_string();
    for step in 0..2 {
        let refused = send(full, &nested, key, wanted.clone()).await.unwrap();
        let refused = json_at(refused, StatusCode::CONFLICT).await;
        assert_eq!(refused["error"]["code"], "invalid_transition");
        if step == 0 {
            archive(full, &inner, "1", StatusCode::OK).await;
        }
    }
    run(close_artifacts, nested.clone()).await;
    let first = send(full, &nested, key, wanted.clone()).await.unwrap();
    assert!(first.headers().get("idempotent-replay").is_none());
    let first = json_at(first, StatusCode::OK).await;
    assert_eq!(first["parent_folder_id"], json!(outer));
    let before = state().await;
    let again = send(full, &nested, key, wanted.clone()).await.unwrap();
    assert_eq!(again.headers()["idempotent-replay"], "true");
    assert_eq!(json_at(again, StatusCode::OK).await, first);
    // Without the read scope the parent is reported as absent, also on a retry.
    let unseen = send(blind, &nested, key, wanted.clone()).await.unwrap();
    let mut expected = first.clone();
    expected["parent_folder_id"] = Value::Null;
    assert_eq!(json_at(unseen, StatusCode::OK).await, expected);
    let refused = send(editor, &nested, key, wanted.clone()).await.unwrap();
    let refused = json_at(refused, StatusCode::FORBIDDEN).await;
    assert_eq!(refused["error"]["code"], "permission_denied");
    let other_reason = json!({ "expected_revision": "1", "reason": "af-other" });
    for (id, body) in [(&outer, wanted), (&nested, other_reason.to_string())] {
        let reused = send(full, id, key, body).await.unwrap();
        let reused = json_at(reused, StatusCode::CONFLICT).await;
        assert_eq!(reused["error"]["code"], "idempotency_conflict");
    }

    // Nothing is put into an archived folder, also not by bytes staged before.
    let refused = [
        call(
            reqwest::Method::POST,
            writer,
            "/folders".to_owned(),
            Uuid::new_v4(),
            json!({ "name": "af-late", "project_id": open, "parent_folder_id": nested })
                .to_string(),
        ),
        call(
            reqwest::Method::PATCH,
            writer,
            format!("/folders/{outer}"),
            Uuid::new_v4(),
            json!({ "expected_revision": "1", "parent_folder_id": nested }).to_string(),
        ),
        call(
            reqwest::Method::POST,
            writer,
            "/artifact-uploads".to_owned(),
            Uuid::new_v4(),
            intent(&nested),
        ),
    ];
    for request in refused {
        let failed = json_at(request.await.unwrap(), StatusCode::UNPROCESSABLE_ENTITY).await;
        assert_eq!(failed["error"]["code"], "invalid_reference");
    }
    let artifact: Uuid = sqlx::query_scalar(
        "SELECT artifact_id FROM aw.artifacts WHERE workspace_id = $1 AND folder_id = $2",
    )
    .bind(ws_uuid)
    .bind(uuid(&nested))
    .fetch_one(admin)
    .await
    .unwrap();
    let mut next = json!({
        "artifact_id": artifact,
        "expected_artifact_revision": "1",
        "name": "af-next.txt",
        "media_type": "text/plain",
        "size_bytes": "4",
        "sha256": sha
    });
    next["project_id"] = json!(open);
    // The artifact and its folder are archived, then only the folder, then only the artifact.
    for (index, sql) in [None, Some(open_artifacts), Some(open_folder)]
        .into_iter()
        .enumerate()
    {
        if let Some(sql) = sql {
            run(sql, nested.clone()).await;
        }
        if index == 2 {
            run(close_artifacts, nested.clone()).await;
        }
        let before = state().await;
        let late = publish(&staged).await.unwrap();
        let late = json_at(late, StatusCode::CONFLICT).await;
        assert_eq!(late["error"]["code"], "upload_state_conflict");
        let version = call(
            reqwest::Method::POST,
            writer,
            "/artifact-uploads".to_owned(),
            Uuid::new_v4(),
            next.to_string(),
        );
        let version = json_at(version.await.unwrap(), StatusCode::CONFLICT).await;
        assert_eq!(version["error"]["code"], "revision_conflict");
        assert_eq!(state().await, before);
    }
    assert_ne!(state().await, before);
    run(open_artifacts, nested.clone()).await;
    json_at(publish(&staged).await.unwrap(), StatusCode::CREATED).await;
    run(close_artifacts, nested.clone()).await;
    run(close_folder, nested.clone()).await;

    // Requests that wait for the workspace clock together are decided in turn. Either the
    // folder is archived empty, or it keeps what was put into it.
    let queued = |wanted: i64| async move {
        let waiting = async {
            loop {
                let blocked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE wait_event_type = 'Lock' AND query LIKE '%aw.workspace_clocks%'",
                )
                .fetch_one(admin)
                .await
                .unwrap();
                if blocked >= wanted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), waiting).await.unwrap();
    };
    for writer_kind in ["create", "move", "upload", "publish"] {
        for archive_first in [true, false] {
            let raced = folder("af-raced", Some(open), None).await;
            let mover = folder("af-mover", Some(open), None).await;
            let (path, body) = match writer_kind {
                "create" => (
                    "/folders".to_owned(),
                    json!({ "name": "af-in", "project_id": open, "parent_folder_id": raced })
                        .to_string(),
                ),
                "move" => (
                    format!("/folders/{mover}"),
                    json!({ "expected_revision": "1", "parent_folder_id": raced }).to_string(),
                ),
                "upload" => ("/artifact-uploads".to_owned(), intent(&raced)),
                _ => {
                    let ready = upload(&raced).await;
                    stage(ready.clone()).await;
                    (
                        format!("/artifact-uploads/{ready}/publish"),
                        "{}".to_owned(),
                    )
                }
            };
            let method = if writer_kind == "move" {
                reqwest::Method::PATCH
            } else {
                reqwest::Method::POST
            };
            let mut held = admin.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
                .bind(ws_uuid)
                .execute(&mut *held)
                .await
                .unwrap();
            let answer = |response: reqwest::Response| async move {
                let status = response.status();
                (status, json_at(response, status).await)
            };
            // The second request is sent only once the first one waits.
            let closing = async {
                if !archive_first {
                    queued(1).await;
                }
                let response = send(full, &raced, Uuid::new_v4(), at("1").to_string());
                answer(response.await.unwrap()).await
            };
            let filling = async {
                if archive_first {
                    queued(1).await;
                }
                let response = call(method, writer, path, Uuid::new_v4(), body);
                answer(response.await.unwrap()).await
            };
            let release = async {
                queued(2).await;
                held.commit().await.unwrap();
            };
            let (closed, filled, ()) = tokio::join!(closing, filling, release);
            let what = format!("{writer_kind} {archive_first}: {} {}", closed.1, filled.1);
            // An upload that waits for its publication already holds the folder.
            if archive_first && writer_kind != "publish" {
                assert_eq!(closed.0, StatusCode::OK, "{what}");
                assert_eq!(filled.0, StatusCode::UNPROCESSABLE_ENTITY, "{what}");
                assert_eq!(filled.1["error"]["code"], "invalid_reference");
            } else {
                assert!(filled.0.is_success(), "{what}");
                assert_eq!(closed.0, StatusCode::CONFLICT, "{what}");
                assert_eq!(closed.1["error"]["code"], "invalid_transition");
            }
            let consistent: bool = sqlx::query_scalar(
                "SELECT (f.archived_at IS NULL) = (
                    EXISTS (SELECT FROM aw.folders c
                            WHERE c.workspace_id = f.workspace_id
                              AND c.parent_folder_id = f.folder_id AND c.archived_at IS NULL)
                    OR EXISTS (SELECT FROM aw.artifacts a
                               WHERE a.workspace_id = f.workspace_id
                                 AND a.folder_id = f.folder_id AND a.archived_at IS NULL))
                 FROM aw.folders f WHERE f.workspace_id = $1 AND f.folder_id = $2",
            )
            .bind(ws_uuid)
            .bind(uuid(&raced))
            .fetch_one(admin)
            .await
            .unwrap();
            assert!(consistent, "{what}");
        }
    }
}

async fn verify_artifact_lifecycle(
    hub: &Hub,
    admin: &PgPool,
    root: &std::path::Path,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    use reqwest::Method;

    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let uuid = |id: &str| Uuid::parse_str(id).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let human = |path: String, body: Value| async move {
        mutate(hub, cookie, csrf, &path, body, StatusCode::CREATED).await
    };
    // Uploads left open by the earlier scenarios would use up the workspace quota.
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET state = 'failed', failure_code = 'test', finished_at = clock_timestamp()
         WHERE workspace_id = $1 AND state IN ('pending', 'staged')",
    )
    .bind(ws_uuid)
    .execute(admin)
    .await
    .unwrap();
    let mut projects = Vec::new();
    for (name, visibility) in [
        ("AL Open", "workspace"),
        ("AL Other", "workspace"),
        ("AL Restricted", "restricted"),
        ("AL Archived", "workspace"),
    ] {
        let created = human(
            format!("{prefix}/projects"),
            json!({ "name": name, "visibility": visibility, "review_policy": {} }),
        )
        .await;
        projects.push(text(&created["project_id"]));
    }
    let [open, other, restricted, gone] = [&projects[0], &projects[1], &projects[2], &projects[3]];
    let owner_id: String = sqlx::query_scalar(
        "SELECT principal_id::text FROM aw.principals p
         JOIN aw.human_users u USING (user_id)
         WHERE p.workspace_id = $1 AND u.login_key = 'owner@example.test'",
    )
    .bind(ws_uuid)
    .fetch_one(admin)
    .await
    .unwrap();
    let agent = human(
        format!("{prefix}/agents"),
        json!({ "display_name": "al-agent" }),
    )
    .await;
    let agent_id = text(&agent["agent_id"]);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for (principal, scopes) in [
        (
            &owner_id,
            json!([
                "artifacts.write",
                "artifacts.delete",
                "artifacts.read",
                "workspace.read"
            ]),
        ),
        (&owner_id, json!(["artifacts.write"])),
        (&owner_id, json!(["artifacts.delete"])),
        (&owner_id, json!(["artifacts.read"])),
        (&agent_id, json!(["artifacts.write", "artifacts.read"])),
    ] {
        let token = human(
            format!("{prefix}/credentials"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
        )
        .await;
        tokens.push(text(&token["token"]));
    }
    let [full, writer, remover, reader, agent] =
        [&tokens[0], &tokens[1], &tokens[2], &tokens[3], &tokens[4]];

    let send = |method: Method, token: &str, path: String, key: Uuid, body: String| {
        hub.client
            .request(method, format!("{}{prefix}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key.to_string())
            .body(body)
            .send()
    };
    let get = |token: &str, path: String, status: StatusCode| {
        let request = hub
            .client
            .get(format!("{}{prefix}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token}"))
            .send();
        async move { json_at(request.await.unwrap(), status).await }
    };
    let edit = |token: &str, id: &str, body: Value, status: StatusCode| {
        let path = format!("/artifacts/{id}");
        let request = send(Method::PATCH, token, path, Uuid::new_v4(), body.to_string());
        async move { json_at(request.await.unwrap(), status).await }
    };
    let at = |revision: &str| json!({ "expected_revision": revision, "reason": "al-reason" });
    let archive = |token: &str, id: &str, revision: &str, status: StatusCode| {
        let path = format!("/artifacts/{id}/archive");
        let body = at(revision).to_string();
        let request = send(Method::POST, token, path, Uuid::new_v4(), body);
        async move { json_at(request.await.unwrap(), status).await }
    };
    let folder = |name: &'static str, project: Option<&String>| {
        let mut body = json!({ "name": name });
        if let Some(project) = project {
            body["project_id"] = json!(project);
        }
        let created = human(format!("{prefix}/folders"), body);
        async move { text(&created.await["folder_id"]) }
    };
    // Every upload declares the same four bytes.
    let sha = hex(&Sha256::digest(b"body"));
    let intent = |name: &str, extra: Value| {
        let mut body = json!({
            "name": name,
            "media_type": "text/plain",
            "size_bytes": "4",
            "sha256": sha
        });
        for (field, value) in extra.as_object().unwrap() {
            body[field] = value.clone();
        }
        body.to_string()
    };
    let upload = |token: &str, name: &str, extra: Value| {
        let path = "/artifact-uploads".to_owned();
        let request = send(
            Method::POST,
            token,
            path,
            Uuid::new_v4(),
            intent(name, extra),
        );
        async move {
            let made = json_at(request.await.unwrap(), StatusCode::CREATED).await;
            text(&made["upload_id"])
        }
    };
    let stage = |token: &str, upload: &str, status: StatusCode| {
        let request = hub
            .client
            .put(format!(
                "{}{prefix}/artifact-uploads/{upload}/content",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/octet-stream")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body("body")
            .send();
        async move { json_at(request.await.unwrap(), status).await }
    };
    let publish = |token: &str, upload: &str| {
        let path = format!("/artifact-uploads/{upload}/publish");
        send(Method::POST, token, path, Uuid::new_v4(), "{}".to_owned())
    };
    // A published artifact at revision 2, as its ID and version ID.
    let file = |name: &'static str, extra: Value| async move {
        let made = upload(full, name, extra).await;
        stage(full, &made, StatusCode::OK).await;
        let version = json_at(publish(full, &made).await.unwrap(), StatusCode::CREATED).await;
        assert_eq!(version["revision"], "2");
        (
            text(&version["artifact_id"]),
            text(&version["artifact_version_id"]),
        )
    };
    let owner_of = |upload: String| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT artifact_id::text FROM aw.artifact_uploads WHERE upload_id = $1",
        )
        .bind(uuid(&upload))
        .fetch_one(admin)
        .await
        .unwrap()
    };
    // Everything a refused request could have touched.
    let state = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT concat(
                (SELECT string_agg(a::text, ';' ORDER BY a.artifact_id)
                 FROM aw.artifacts a WHERE a.workspace_id = $1),
                (SELECT string_agg(u::text, ';' ORDER BY u.upload_id)
                 FROM aw.artifact_uploads u WHERE u.workspace_id = $1),
                (SELECT string_agg(v::text, ';' ORDER BY v.artifact_version_id)
                 FROM aw.artifact_versions v WHERE v.workspace_id = $1),
                (SELECT string_agg(o::text, ';' ORDER BY o.object_id)
                 FROM aw.workspace_objects o WHERE o.workspace_id = $1),
                (SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.outbox_events WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.operations WHERE workspace_id = $1))",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let run = |sql: &'static str, id: String| async move {
        sqlx::query(sql)
            .bind(uuid(&id))
            .execute(admin)
            .await
            .unwrap();
    };
    let bare = |mut failed: Value| {
        failed["error"]
            .as_object_mut()
            .unwrap()
            .remove("request_id")
            .unwrap();
        failed
    };
    // The event, the audit record and the lookup row that one change leaves behind.
    let recorded = |id: String, project: Option<String>, revision: i64, action: &'static str| async move {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT
               (SELECT count(*) FROM aw.outbox_events
                WHERE workspace_id = $1 AND aggregate_type = 'artifact' AND aggregate_id = $2
                  AND event_type = 'artifact.changed' AND aggregate_version = $4
                  AND payload = '{\"change\": \"updated\"}'::jsonb
                  AND project_id IS NOT DISTINCT FROM $3),
               (SELECT count(*) FROM aw.audit_records
                WHERE workspace_id = $1 AND target_type = 'artifact' AND target_id = $2
                  AND target_version = $4 AND action = $5 AND result = 'succeeded'
                  AND reason IS NOT DISTINCT FROM
                      CASE WHEN $5 = 'artifacts.delete' THEN 'al-reason' END
                  AND project_id IS NOT DISTINCT FROM $3),
               (SELECT count(*) FROM aw.artifacts a
                JOIN aw.workspace_objects o
                  ON o.workspace_id = a.workspace_id AND o.object_id = a.artifact_id
                 AND o.object_type = 'artifact'
                 AND o.archived_at IS NOT DISTINCT FROM a.archived_at
                WHERE a.workspace_id = $1 AND a.artifact_id = $2 AND a.revision = $4
                  AND a.project_id IS NOT DISTINCT FROM $3
                  AND (a.archived_at IS NOT NULL) = ($5 = 'artifacts.delete'))",
        )
        .bind(ws_uuid)
        .bind(uuid(&id))
        .bind(project.map(|id| uuid(&id)))
        .bind(revision)
        .bind(action)
        .fetch_one(admin)
        .await
        .unwrap()
    };

    // Rename and move in both scopes, then archive. No version or byte changes.
    for project in [Some(open), None] {
        let scope = project.map_or(json!({}), |id| json!({ "project_id": id }));
        let place = folder("al-place", project).await;
        let (id, version) = file("al-sentinel.txt", scope).await;
        let bytes = format!("/artifacts/{id}/versions/{version}/content");
        let mut current = get(full, format!("/artifacts/{id}"), StatusCode::OK).await;
        for (revision, change) in [
            ("3", json!({ "name": "al-sentinel-renamed.txt" })),
            ("4", json!({ "folder_id": place })),
            // An edit that names no field is valid and still counts as a revision.
            ("5", json!({})),
            ("6", json!({ "name": "al-sentinel.txt", "folder_id": null })),
            ("7", json!({ "folder_id": place })),
        ] {
            let number: i64 = revision.parse().unwrap();
            let mut body = change.clone();
            body["expected_revision"] = json!((number - 1).to_string());
            let changed = edit(full, &id, body, StatusCode::OK).await;
            current["revision"] = json!(revision);
            for (field, value) in change.as_object().unwrap() {
                current[field] = value.clone();
            }
            assert_eq!(changed, current);
            assert_eq!(changed["current_version_id"], json!(version));
            let read = get(full, format!("/artifacts/{id}"), StatusCode::OK).await;
            assert_eq!(read, changed);
            let left = recorded(id.clone(), project.cloned(), number, "artifacts.write").await;
            assert_eq!(left, (1, 1, 1));
        }

        let archived = archive(full, &id, "7", StatusCode::OK).await;
        current["revision"] = json!("8");
        current["status"] = json!("archived");
        assert_eq!(archived, current);
        let left = recorded(id.clone(), project.cloned(), 8, "artifacts.delete").await;
        assert_eq!(left, (1, 1, 1));
        for path in [
            format!("/artifacts/{id}"),
            format!("/artifacts/{id}/versions"),
            format!("/artifacts/{id}/versions/{version}"),
            bytes.clone(),
        ] {
            let failed = get(full, path, StatusCode::NOT_FOUND).await;
            assert_eq!(failed["error"]["code"], "not_found");
        }
        let items = get(full, "/artifacts?limit=200".to_owned(), StatusCode::OK).await;
        let items = items["items"].as_array().unwrap().clone();
        assert!(items.iter().all(|item| item["artifact_id"] != json!(id)));
        let search = "/search?q=al-sentinel&kind=artifact&limit=40".to_owned();
        let hits = get(full, search, StatusCode::OK).await;
        assert_eq!(hits["items"], json!([]));
        // The version, its reference and its bytes are all retained.
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_versions v
             JOIN aw.artifact_blob_refs r USING (workspace_id, artifact_version_id)
             JOIN aw.artifact_blobs b ON b.workspace_id = v.workspace_id AND b.sha256 = r.sha256
             WHERE v.artifact_version_id = $1 AND v.withdrawn_at IS NULL
               AND b.state = 'available'",
        )
        .bind(uuid(&version))
        .fetch_one(admin)
        .await
        .unwrap();
        assert_eq!(kept, 1);
        let stored = root.join(format!("blobs/{workspace}/sha256/{}/{sha}", &sha[..2]));
        assert_eq!(fs::read(stored).unwrap(), b"body");
        // The folder is free once its only artifact is archived.
        let path = format!("/folders/{place}/archive");
        let closed = send(
            Method::POST,
            full,
            path,
            Uuid::new_v4(),
            at("1").to_string(),
        );
        json_at(closed.await.unwrap(), StatusCode::OK).await;
    }

    // Artifacts and folders that do not resolve.
    let in_project = |id: &String| json!({ "project_id": id });
    let (target, target_version) = file("al-target.txt", in_project(open)).await;
    let (loose, _) = file("al-loose.txt", json!({})).await;
    let (hidden, _) = file("al-hidden.txt", in_project(restricted)).await;
    let (in_gone, _) = file("al-in-gone.txt", in_project(gone)).await;
    let (closed, _) = file("al-closed.txt", in_project(open)).await;
    archive(full, &closed, "2", StatusCode::OK).await;
    let (withdrawn, only) = file("al-withdrawn.txt", in_project(open)).await;
    let path = format!("/artifacts/{withdrawn}/versions/{only}/tombstone");
    let body = at("2").to_string();
    let request = send(Method::POST, full, path, Uuid::new_v4(), body);
    json_at(request.await.unwrap(), StatusCode::OK).await;
    let holder = folder("al-holder", Some(open)).await;
    let draft = upload(
        full,
        "al-draft.txt",
        json!({ "project_id": open, "folder_id": holder }),
    )
    .await;
    let unpublished = owner_of(draft).await;
    let hidden_draft = upload(full, "al-hidden-draft.txt", in_project(restricted)).await;
    let hidden_draft = owner_of(hidden_draft).await;
    let gone_draft = upload(full, "al-gone-draft.txt", in_project(gone)).await;
    let gone_draft = owner_of(gone_draft).await;
    let place = folder("al-in-open", Some(open)).await;
    let place_other = folder("al-in-other", Some(other)).await;
    let place_loose = folder("al-in-none", None).await;
    let place_hidden = folder("al-in-hidden", Some(restricted)).await;
    let place_gone = folder("al-in-gone", Some(gone)).await;
    let place_closed = folder("al-in-closed", Some(open)).await;
    let hidden_key = Uuid::new_v4();
    let hidden_edit = json!({ "expected_revision": "2", "name": "al-hidden-2.txt" }).to_string();
    let hidden_path = format!("/artifacts/{hidden}");
    let first = send(
        Method::PATCH,
        full,
        hidden_path.clone(),
        hidden_key,
        hidden_edit.clone(),
    );
    json_at(first.await.unwrap(), StatusCode::OK).await;
    let close_folder = "UPDATE aw.folders SET archived_at = clock_timestamp() WHERE folder_id = $1";
    run(close_folder, place_closed.clone()).await;
    run(
        "UPDATE aw.projects SET archived_at = clock_timestamp() WHERE project_id = $1",
        gone.clone(),
    )
    .await;
    run(
        "UPDATE aw.project_grants SET revoked_at = clock_timestamp() WHERE project_id = $1",
        restricted.clone(),
    )
    .await;
    let before = state().await;
    // Once the project is hidden, so is the first result.
    let lost = send(Method::PATCH, full, hidden_path, hidden_key, hidden_edit);
    json_at(lost.await.unwrap(), StatusCode::NOT_FOUND).await;
    let unknown = Uuid::new_v4().to_string();
    let mut failures = Vec::new();
    for id in [
        &unknown,
        &hidden,
        &in_gone,
        &closed,
        // Without a current version, an artifact the caller cannot see is no different.
        &hidden_draft,
        &gone_draft,
        // One the caller may archive still cannot be edited.
        &withdrawn,
        &unpublished,
    ] {
        let live = [&withdrawn, &unpublished].contains(&id);
        for revision in ["1", "2", "3", "9"] {
            for body in [
                json!({ "expected_revision": revision, "name": "al-no.txt" }),
                json!({ "expected_revision": revision, "folder_id": unknown }),
            ] {
                failures.push(bare(edit(full, id, body, StatusCode::NOT_FOUND).await));
            }
            if !live {
                failures.push(bare(
                    archive(full, id, revision, StatusCode::NOT_FOUND).await,
                ));
            }
        }
        // A missing permission is refused before the artifact is looked at.
        let body = json!({ "expected_revision": "2", "name": "al-no.txt" });
        for denied in [
            edit(reader, id, body.clone(), StatusCode::FORBIDDEN).await,
            edit(remover, id, body, StatusCode::FORBIDDEN).await,
            archive(reader, id, "2", StatusCode::FORBIDDEN).await,
            archive(writer, id, "2", StatusCode::FORBIDDEN).await,
        ] {
            assert_eq!(denied["error"]["code"], "permission_denied");
        }
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "not_found");

    let mut failures = Vec::new();
    for (token, id, folder) in [
        (full, &target, &unknown),
        (full, &target, &place_closed),
        (full, &target, &place_hidden),
        (full, &target, &place_gone),
        // Another scope is refused even where the caller may write to both.
        (full, &target, &place_other),
        (full, &target, &place_loose),
        (full, &loose, &place),
        (full, &loose, &place_hidden),
        // A folder must be readable, which takes the read scope.
        (writer, &target, &place),
        (writer, &loose, &unknown),
    ] {
        let body = json!({ "expected_revision": "2", "folder_id": folder });
        failures.push(bare(
            edit(token, id, body, StatusCode::UNPROCESSABLE_ENTITY).await,
        ));
        // A stale revision is refused before the folder is looked at.
        let body = json!({ "expected_revision": "1", "folder_id": folder });
        let stale = edit(token, id, body, StatusCode::CONFLICT).await;
        assert_eq!(stale["error"]["code"], "revision_conflict");
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "invalid_reference");
    let stale = archive(full, &target, "3", StatusCode::CONFLICT).await;
    assert_eq!(stale["error"]["code"], "revision_conflict");

    let edit_path = format!("/artifacts/{target}");
    let archive_path = format!("/artifacts/{target}/archive");
    let mut bad = vec![
        (Method::PATCH, json!({ "name": "al" }).to_string()),
        (
            Method::PATCH,
            json!({ "expected_revision": "2", "folder_id": place.to_uppercase() }).to_string(),
        ),
        (
            Method::PATCH,
            json!({ "expected_revision": "2", "project_id": other }).to_string(),
        ),
        (Method::POST, json!({ "reason": "al" }).to_string()),
        (
            Method::POST,
            json!({ "expected_revision": "2" }).to_string(),
        ),
        (
            Method::POST,
            json!({ "expected_revision": "2", "reason": "al", "force": true }).to_string(),
        ),
    ];
    for name in [
        json!(null),
        json!(""),
        json!("x".repeat(201)),
        json!("al/a"),
        json!("al\\a"),
        json!("al\u{0}a"),
        json!("al\na"),
    ] {
        let body = json!({ "expected_revision": "2", "name": name });
        bad.push((Method::PATCH, body.to_string()));
    }
    for reason in [json!(null), json!(""), json!("x".repeat(1001))] {
        let body = json!({ "expected_revision": "2", "reason": reason });
        bad.push((Method::POST, body.to_string()));
    }
    for revision in [json!(2), json!("0"), json!("02"), json!(null)] {
        let mut body = json!({ "expected_revision": revision });
        bad.push((Method::PATCH, body.to_string()));
        body["reason"] = json!("al");
        bad.push((Method::POST, body.to_string()));
    }
    for method in [Method::PATCH, Method::POST] {
        for body in ["", "null", r#"["2"]"#] {
            bad.push((method.clone(), body.to_owned()));
        }
    }
    for (method, body) in bad {
        let path = if method == Method::PATCH {
            edit_path.clone()
        } else {
            archive_path.clone()
        };
        let response = send(method, full, path, Uuid::new_v4(), body.clone()).await;
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let failed = json_at(response, StatusCode::BAD_REQUEST).await;
        assert_eq!(failed["error"]["code"], "invalid_request", "{body}");
    }
    // The browser path needs the CSRF proof.
    let browser = |method: Method, path: &str, body: Value, proof: String| {
        hub.client
            .request(method, format!("{}{prefix}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", proof)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&body)
            .send()
    };
    let rename = json!({ "expected_revision": "2", "name": "al-browser.txt" });
    for (method, path, body) in [
        (Method::PATCH, &edit_path, rename.clone()),
        (Method::POST, &archive_path, at("2")),
    ] {
        let failed = browser(method, path, body, "0".repeat(64)).await.unwrap();
        let failed = json_at(failed, StatusCode::FORBIDDEN).await;
        assert_eq!(failed["error"]["code"], "csrf_failed");
    }
    assert_eq!(state().await, before);
    let changed = browser(Method::PATCH, &edit_path, rename, csrf.to_owned()).await;
    let changed = json_at(changed.unwrap(), StatusCode::OK).await;
    assert_eq!(changed["name"], "al-browser.txt");

    // An artifact without a current version, whether never published or fully withdrawn,
    // holds its folder until it is archived. The answer then names no version.
    for case in ["pending", "staged", "failed", "expired", "withdrawn"] {
        let name = format!("al-bare-{case}.txt");
        let (id, folder_id) = if case == "pending" {
            (unpublished.clone(), holder.clone())
        } else {
            let folder_id = folder("al-bare", Some(open)).await;
            let mut extra = json!({ "project_id": open, "folder_id": folder_id });
            if case == "failed" {
                extra["sha256"] = json!("0".repeat(64));
            }
            let mut made = upload(full, &name, extra).await;
            let id = owner_of(made.clone()).await;
            match case {
                "staged" => {
                    stage(full, &made, StatusCode::OK).await;
                }
                "failed" => {
                    stage(full, &made, StatusCode::UNPROCESSABLE_ENTITY).await;
                }
                "expired" => {
                    run(
                        "UPDATE aw.artifact_uploads
                         SET created_at = clock_timestamp() - interval '2 days',
                             expires_at = clock_timestamp() - interval '1 day'
                         WHERE upload_id = $1",
                        made,
                    )
                    .await;
                }
                _ => {
                    // Two versions, so that withdrawing one of them is not enough.
                    let mut versions = Vec::new();
                    for revision in ["2", "3"] {
                        stage(full, &made, StatusCode::OK).await;
                        let done = publish(full, &made).await.unwrap();
                        let done = json_at(done, StatusCode::CREATED).await;
                        versions.push(text(&done["artifact_version_id"]));
                        if revision == "2" {
                            let next = json!({
                                "artifact_id": id, "expected_artifact_revision": revision
                            });
                            made = upload(full, &name, next).await;
                        }
                    }
                    for (version, revision) in versions.iter().zip(["3", "4"]) {
                        let path = format!("/artifacts/{id}/versions/{version}/tombstone");
                        let body = at(revision).to_string();
                        let request = send(Method::POST, full, path, Uuid::new_v4(), body);
                        json_at(request.await.unwrap(), StatusCode::OK).await;
                    }
                }
            }
            (id, folder_id)
        };
        let name = if case == "pending" {
            "al-draft.txt".to_owned()
        } else {
            name
        };
        let seen: i64 = if case == "withdrawn" { 5 } else { 1 };
        let revision = seen.to_string();
        let close_place = || {
            let path = format!("/folders/{folder_id}/archive");
            let body = at("1").to_string();
            send(Method::POST, full, path, Uuid::new_v4(), body)
        };
        let held = json_at(close_place().await.unwrap(), StatusCode::CONFLICT).await;
        assert_eq!(held["error"]["code"], "invalid_transition", "{case}");
        // Search is the read that shows it, with the revision an archive needs.
        let search = format!("/search?q={name}&kind=artifact&limit=40");
        let hits = get(full, search.clone(), StatusCode::OK).await;
        assert_eq!(
            hits["items"],
            json!([{
                "ref": {
                    "kind": "artifact", "id": id, "project_id": open, "revision": revision
                },
                "title": name
            }]),
            "{case}"
        );
        get(full, format!("/artifacts/{id}"), StatusCode::NOT_FOUND).await;
        let before = state().await;
        let stale = archive(full, &id, "9", StatusCode::CONFLICT).await;
        assert_eq!(stale["error"]["code"], "revision_conflict", "{case}");
        assert_eq!(state().await, before, "{case}");

        let key = Uuid::new_v4();
        let close = || {
            let path = format!("/artifacts/{id}/archive");
            send(Method::POST, full, path, key, at(&revision).to_string())
        };
        let done = json_at(close().await.unwrap(), StatusCode::OK).await;
        assert_eq!(
            done,
            json!({
                "artifact_id": id,
                "revision": (seen + 1).to_string(),
                "name": name,
                "status": "archived",
                "owner": { "principal_id": owner_id, "kind": "human" },
                "folder_id": folder_id,
                "project_id": open
            }),
            "{case}"
        );
        let left = recorded(id.clone(), Some(open.clone()), seen + 1, "artifacts.delete").await;
        assert_eq!(left, (1, 1, 1), "{case}");
        let still_open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_uploads
             WHERE artifact_id = $1 AND state IN ('pending', 'staged')",
        )
        .bind(uuid(&id))
        .fetch_one(admin)
        .await
        .unwrap();
        assert_eq!(still_open, 0, "{case}");
        let before = state().await;
        let again = close().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_at(again, StatusCode::OK).await, done, "{case}");
        let next = (seen + 1).to_string();
        archive(full, &id, &next, StatusCode::NOT_FOUND).await;
        get(full, format!("/artifacts/{id}"), StatusCode::NOT_FOUND).await;
        let hits = get(full, search, StatusCode::OK).await;
        assert_eq!(hits["items"], json!([]), "{case}");
        assert_eq!(state().await, before, "{case}");
        json_at(close_place().await.unwrap(), StatusCode::OK).await;
    }

    // A retry returns the first result, and the key is bound to its body and artifact.
    let key = Uuid::new_v4();
    let wanted = json!({ "expected_revision": "3", "folder_id": place }).to_string();
    let patch = |token: &str, id: &str, body: String| {
        send(Method::PATCH, token, format!("/artifacts/{id}"), key, body)
    };
    let first = patch(full, &target, wanted.clone()).await.unwrap();
    assert!(first.headers().get("idempotent-replay").is_none());
    let first = json_at(first, StatusCode::OK).await;
    assert_eq!(first["folder_id"], json!(place));
    let before = state().await;
    let again = patch(full, &target, wanted.clone()).await.unwrap();
    assert_eq!(again.headers()["idempotent-replay"], "true");
    assert_eq!(json_at(again, StatusCode::OK).await, first);
    // Without the read scope the folder is reported as absent.
    let mut unseen = first.clone();
    unseen["folder_id"] = Value::Null;
    let blind = patch(writer, &target, wanted.clone()).await.unwrap();
    assert_eq!(json_at(blind, StatusCode::OK).await, unseen);
    let refused = patch(remover, &target, wanted.clone()).await.unwrap();
    json_at(refused, StatusCode::FORBIDDEN).await;
    let to_root = json!({ "expected_revision": "3", "folder_id": null }).to_string();
    let no_folder = json!({ "expected_revision": "3" }).to_string();
    for (id, body) in [(&loose, wanted), (&target, to_root), (&target, no_folder)] {
        let reused = patch(full, id, body).await.unwrap();
        let reused = json_at(reused, StatusCode::CONFLICT).await;
        assert_eq!(reused["error"]["code"], "idempotency_conflict");
    }
    assert_eq!(state().await, before);
    // A caller without the read scope may still rename, and the artifact stays in place.
    let body = json!({ "expected_revision": "4", "name": "al-target.txt" });
    let blind = edit(writer, &target, body, StatusCode::OK).await;
    assert_eq!(blind["folder_id"], Value::Null);
    let read = get(full, format!("/artifacts/{target}"), StatusCode::OK).await;
    assert_eq!(read["folder_id"], json!(place));

    // Archiving closes every open upload of the artifact, whoever started it, and so
    // gives back the quota. The staged bytes are left to the storage cleanup.
    let next = || json!({ "artifact_id": target, "expected_artifact_revision": "5" });
    let mut open_uploads = Vec::new();
    for index in 0..4 {
        let made = upload(agent, "al-next.txt", next()).await;
        if index < 2 {
            stage(agent, &made, StatusCode::OK).await;
        }
        open_uploads.push(made);
    }
    let elsewhere = || intent("al-elsewhere.txt", json!({ "project_id": open }));
    let start = || {
        let path = "/artifact-uploads".to_owned();
        send(Method::POST, agent, path, Uuid::new_v4(), elsewhere())
    };
    let refused = json_at(start().await.unwrap(), StatusCode::CONFLICT).await;
    assert_eq!(refused["error"]["code"], "quota_blocked");
    // An unreleased pin keeps the artifact, and the refusal leaves the key free.
    sqlx::query(
        "INSERT INTO aw.artifact_pins (workspace_id, pin_id, artifact_version_id,
            owner_principal_id, purpose, purpose_reference, created_at)
         VALUES ($1, $2, $2, $3, 'evidence', $2, clock_timestamp())",
    )
    .bind(ws_uuid)
    .bind(uuid(&target_version))
    .bind(uuid(&owner_id))
    .execute(admin)
    .await
    .unwrap();
    let key = Uuid::new_v4();
    let close = |token: &str, id: &str, reason: &str| {
        let body = json!({ "expected_revision": "5", "reason": reason }).to_string();
        let path = format!("/artifacts/{id}/archive");
        send(Method::POST, token, path, key, body)
    };
    let before = state().await;
    let pinned = close(full, &target, "al-reason").await.unwrap();
    let pinned = json_at(pinned, StatusCode::CONFLICT).await;
    assert_eq!(pinned["error"]["code"], "invalid_transition");
    assert_eq!(state().await, before);
    run(
        "UPDATE aw.artifact_pins SET released_at = clock_timestamp() WHERE pin_id = $1",
        target_version.clone(),
    )
    .await;
    // Bytes are refused for an archived artifact even while its upload is still open.
    let set_archived =
        "UPDATE aw.artifacts SET archived_at = clock_timestamp() WHERE artifact_id = $1";
    run(set_archived, target.clone()).await;
    let before = state().await;
    for made in &open_uploads {
        let failed = stage(agent, made, StatusCode::CONFLICT).await;
        assert_eq!(failed["error"]["code"], "upload_state_conflict");
    }
    assert_eq!(state().await, before);
    let staged_file = |upload: &str| root.join(format!("staging/{workspace}/{upload}.part"));
    assert!(!staged_file(&open_uploads[2]).exists());
    run(
        "UPDATE aw.artifacts SET archived_at = NULL WHERE artifact_id = $1",
        target.clone(),
    )
    .await;

    let done = close(full, &target, "al-reason").await.unwrap();
    assert!(done.headers().get("idempotent-replay").is_none());
    let done = json_at(done, StatusCode::OK).await;
    assert_eq!(done["status"], "archived");
    assert_eq!(done["revision"], "6");
    assert_eq!(done["folder_id"], json!(place));
    let finished: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.artifact_uploads u
         JOIN aw.artifacts a USING (workspace_id, artifact_id)
         WHERE a.artifact_id = $1 AND u.state = 'failed'
           AND u.failure_code = 'artifact_archived' AND u.finished_at = a.archived_at",
    )
    .bind(uuid(&target))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(finished, 4);
    let before = state().await;
    for (index, made) in open_uploads.iter().enumerate() {
        assert_eq!(staged_file(made).exists(), index < 2);
        let failed = stage(agent, made, StatusCode::CONFLICT).await;
        assert_eq!(failed["error"]["code"], "upload_state_conflict");
        let late = json_at(publish(agent, made).await.unwrap(), StatusCode::CONFLICT).await;
        assert_eq!(late["error"]["code"], "upload_state_conflict");
        let path = format!("/artifact-uploads/{made}");
        get(agent, path, StatusCode::NOT_FOUND).await;
    }
    let again = close(full, &target, "al-reason").await.unwrap();
    assert_eq!(again.headers()["idempotent-replay"], "true");
    assert_eq!(json_at(again, StatusCode::OK).await, done);
    let blind = close(remover, &target, "al-reason").await.unwrap();
    let mut unseen = done.clone();
    unseen["folder_id"] = Value::Null;
    assert_eq!(json_at(blind, StatusCode::OK).await, unseen);
    let refused = close(writer, &target, "al-reason").await.unwrap();
    json_at(refused, StatusCode::FORBIDDEN).await;
    for (id, reason) in [(&loose, "al-reason"), (&target, "al-other")] {
        let reused = close(full, id, reason).await.unwrap();
        let reused = json_at(reused, StatusCode::CONFLICT).await;
        assert_eq!(reused["error"]["code"], "idempotency_conflict");
    }
    assert_eq!(state().await, before);
    let started = json_at(start().await.unwrap(), StatusCode::CREATED).await;
    // An upload of another artifact is left alone.
    let path = format!("/artifact-uploads/{}", text(&started["upload_id"]));
    let started = get(agent, path, StatusCode::OK).await;
    assert_eq!(started["status"], "awaiting_bytes");

    // Knowledge cannot newly link an archived artifact, but a link it already has stays.
    let (linked, linked_version) = file("al-linked.txt", in_project(open)).await;
    let (live, live_version) = file("al-live.txt", in_project(open)).await;
    let write = |path: String, body: Value, status: StatusCode| async move {
        json_at(
            browser(Method::POST, &path, body, csrf.to_owned())
                .await
                .unwrap(),
            status,
        )
        .await
    };
    let entry = |link: Option<(&str, &str)>| {
        let mut body = json!({
            "kind": "note",
            "title": "al-note",
            "reason": "al-reason",
            "project_id": open,
            "body": "al-text"
        });
        if let Some((id, version)) = link {
            body["artifact"] = json!({ "artifact_id": id, "artifact_version_id": version });
        }
        body
    };
    let revision_of = |revision: &str, link: Option<(&str, &str)>| {
        let mut body = json!({
            "expected_revision": revision,
            "title": "al-note",
            "reason": "al-reason",
            "body": "al-text"
        });
        if let Some((id, version)) = link {
            body["artifact"] = json!({ "artifact_id": id, "artifact_version_id": version });
        }
        body
    };
    let create = || "/knowledge".to_owned();
    let made = write(
        create(),
        entry(Some((&linked, &linked_version))),
        StatusCode::CREATED,
    )
    .await;
    let plain = write(create(), entry(None), StatusCode::CREATED).await;
    let linking = format!("/knowledge/{}/versions", text(&made["knowledge_id"]));
    let unlinked = format!("/knowledge/{}/versions", text(&plain["knowledge_id"]));
    archive(full, &linked, "2", StatusCode::OK).await;
    let notes = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT concat(
                (SELECT string_agg(i::text, ';' ORDER BY i.knowledge_id)
                 FROM aw.knowledge_items i WHERE i.workspace_id = $1),
                (SELECT string_agg(v::text, ';' ORDER BY v.knowledge_version_id)
                 FROM aw.knowledge_versions v WHERE v.workspace_id = $1))",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let before = (state().await, notes().await);
    let mut failures = Vec::new();
    for link in [
        (unknown.as_str(), unknown.as_str()),
        (&withdrawn, &only),
        (&linked, &linked_version),
    ] {
        for (path, body) in [
            (create(), entry(Some(link))),
            (unlinked.clone(), revision_of("1", Some(link))),
            // Naming the link again is a new request for it.
            (linking.clone(), revision_of("1", Some(link))),
        ] {
            failures.push(bare(
                write(path, body, StatusCode::UNPROCESSABLE_ENTITY).await,
            ));
        }
    }
    failures.dedup();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["code"], "invalid_reference");
    assert_eq!((state().await, notes().await), before);
    let link_of = |version: &Value| {
        let id = text(&version["knowledge_version_id"]);
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT artifact_version_id::text FROM aw.knowledge_versions
                 WHERE knowledge_version_id = $1",
            )
            .bind(uuid(&id))
            .fetch_one(admin)
            .await
            .unwrap()
        }
    };
    let kept = write(linking.clone(), revision_of("1", None), StatusCode::CREATED).await;
    assert_eq!(link_of(&kept).await.as_ref(), Some(&linked_version));
    // A live artifact can still be linked, also in place of the archived one.
    for (path, revision) in [(linking, "2"), (unlinked, "1")] {
        let body = revision_of(revision, Some((&live, &live_version)));
        let changed = write(path, body, StatusCode::CREATED).await;
        assert_eq!(link_of(&changed).await.as_ref(), Some(&live_version));
    }

    // A tombstone deliberately works on an archived artifact: archiving keeps every
    // version, and there is no other way left to withdraw the content.
    archive(full, &live, "2", StatusCode::OK).await;
    let path = format!("/artifacts/{live}/versions/{live_version}/tombstone");
    let request = send(
        Method::POST,
        full,
        path,
        Uuid::new_v4(),
        at("3").to_string(),
    );
    let gone_version = json_at(request.await.unwrap(), StatusCode::OK).await;
    assert_eq!(gone_version["revision"], "4");
    assert!(gone_version["tombstoned_at"].is_string());
    let left: (bool, bool) = sqlx::query_as(
        "SELECT v.withdrawn_at IS NOT NULL, a.archived_at IS NOT NULL
         FROM aw.artifact_versions v
         JOIN aw.artifacts a USING (workspace_id, artifact_id)
         WHERE v.artifact_version_id = $1",
    )
    .bind(uuid(&live_version))
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(left, (true, true));

    // Requests that wait for the workspace clock together are decided in turn.
    let queued = |wanted: i64| async move {
        let waiting = async {
            loop {
                let blocked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE wait_event_type = 'Lock' AND query LIKE '%aw.workspace_clocks%'",
                )
                .fetch_one(admin)
                .await
                .unwrap();
                if blocked >= wanted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), waiting).await.unwrap();
    };
    for (rival, archive_first, status, code) in [
        ("stage", true, StatusCode::OK, "upload_state_conflict"),
        ("stage", false, StatusCode::OK, ""),
        ("publish", true, StatusCode::OK, "upload_state_conflict"),
        // The publication moves the revision, so the archive has seen an older state.
        ("publish", false, StatusCode::CONFLICT, ""),
        // The same holds for the first publication of an artifact.
        ("first", true, StatusCode::OK, "upload_state_conflict"),
        ("first", false, StatusCode::CONFLICT, ""),
        ("move", true, StatusCode::OK, "not_found"),
        ("move", false, StatusCode::CONFLICT, ""),
        ("folder", true, StatusCode::OK, ""),
        ("folder", false, StatusCode::OK, "invalid_transition"),
    ] {
        let raced_folder = folder("al-raced", Some(open)).await;
        let placed = json!({ "project_id": open, "folder_id": raced_folder });
        let (raced, made, seen) = if rival == "first" {
            let made = upload(full, "al-raced.txt", placed).await;
            (owner_of(made.clone()).await, made, "1")
        } else {
            let (raced, _) = file("al-raced.txt", placed).await;
            let extra = json!({ "artifact_id": raced, "expected_artifact_revision": "2" });
            (raced, upload(full, "al-raced.txt", extra).await, "2")
        };
        if matches!(rival, "publish" | "first") {
            stage(full, &made, StatusCode::OK).await;
        }
        let mut held = admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
            .bind(ws_uuid)
            .execute(&mut *held)
            .await
            .unwrap();
        let answer = |response: reqwest::Response| async move {
            let status = response.status();
            (status, json_at(response, status).await)
        };
        // The second request is sent only once the first one waits.
        let closing = async {
            if !archive_first {
                queued(1).await;
            }
            let path = format!("/artifacts/{raced}/archive");
            let body = at(seen).to_string();
            let response = send(Method::POST, full, path, Uuid::new_v4(), body);
            answer(response.await.unwrap()).await
        };
        let acting = async {
            if archive_first {
                queued(1).await;
            }
            let response = match rival {
                "stage" => {
                    hub.client
                        .put(format!(
                            "{}{prefix}/artifact-uploads/{made}/content",
                            hub.base
                        ))
                        .header("X-AW-Version", "1.0")
                        .header("Content-Type", "application/octet-stream")
                        .header("Authorization", format!("Bearer {full}"))
                        .header("Idempotency-Key", Uuid::new_v4().to_string())
                        .body("body")
                        .send()
                        .await
                }
                "publish" | "first" => publish(full, &made).await,
                "move" => {
                    let body = json!({ "expected_revision": "2", "folder_id": null }).to_string();
                    let path = format!("/artifacts/{raced}");
                    send(Method::PATCH, full, path, Uuid::new_v4(), body).await
                }
                _ => {
                    let path = format!("/folders/{raced_folder}/archive");
                    let body = at("1").to_string();
                    send(Method::POST, full, path, Uuid::new_v4(), body).await
                }
            };
            answer(response.unwrap()).await
        };
        let release = async {
            queued(2).await;
            held.commit().await.unwrap();
        };
        let (done, acted, ()) = tokio::join!(closing, acting, release);
        let what = format!("{rival} {archive_first}: {} {}", done.1, acted.1);
        assert_eq!(done.0, status, "{what}");
        if status == StatusCode::CONFLICT {
            assert_eq!(done.1["error"]["code"], "revision_conflict", "{what}");
        }
        if code.is_empty() {
            assert!(acted.0.is_success(), "{what}");
        } else {
            assert_eq!(acted.1["error"]["code"], code, "{what}");
        }
        // No order leaves an open upload behind an archived artifact.
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.artifact_uploads u
             JOIN aw.artifacts a USING (workspace_id, artifact_id)
             WHERE a.artifact_id = $1 AND a.archived_at IS NOT NULL
               AND u.state IN ('pending', 'staged')",
        )
        .bind(uuid(&raced))
        .fetch_one(admin)
        .await
        .unwrap();
        assert_eq!(left, 0, "{what}");
        if status == StatusCode::CONFLICT {
            let read = get(full, format!("/artifacts/{raced}"), StatusCode::OK).await;
            archive(
                full,
                &raced,
                read["revision"].as_str().unwrap(),
                StatusCode::OK,
            )
            .await;
        }
    }
}

async fn verify_abort_upload(
    hub: &Hub,
    admin: &PgPool,
    root: &std::path::Path,
    workspace: &str,
    cookie: &str,
    csrf: &str,
) {
    let prefix = format!("/v1/workspaces/{workspace}");
    let ws_uuid = Uuid::parse_str(workspace).unwrap();
    let uuid = |id: &str| Uuid::parse_str(id).unwrap();
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let human = |path: String, body: Value| async move {
        mutate(hub, cookie, csrf, &path, body, StatusCode::CREATED).await
    };
    // Uploads left open by the earlier scenarios would use up the workspace quota.
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET state = 'failed', failure_code = 'test', finished_at = clock_timestamp()
         WHERE workspace_id = $1 AND state IN ('pending', 'staged')",
    )
    .bind(ws_uuid)
    .execute(admin)
    .await
    .unwrap();
    let project = human(
        format!("{prefix}/projects"),
        json!({ "name": "AU Restricted", "visibility": "restricted", "review_policy": {} }),
    )
    .await;
    let project = text(&project["project_id"]);
    let owner_id: String = sqlx::query_scalar(
        "SELECT principal_id::text FROM aw.principals p
         JOIN aw.human_users u USING (user_id)
         WHERE p.workspace_id = $1 AND u.login_key = 'owner@example.test'",
    )
    .bind(ws_uuid)
    .fetch_one(admin)
    .await
    .unwrap();
    let made = human(
        format!("{prefix}/agents"),
        json!({ "display_name": "au-agent" }),
    )
    .await;
    let agent_id = text(&made["agent_id"]);
    let expires: String = sqlx::query_scalar(
        "SELECT to_char((clock_timestamp() + interval '7 days') AT TIME ZONE 'UTC',
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    for principal in [&owner_id, &agent_id] {
        human(
            format!("{prefix}/projects/{project}/grants"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": ["artifacts.write", "artifacts.read", "artifacts.delete"] }
            }),
        )
        .await;
    }
    let mut tokens = Vec::new();
    for (principal, scopes) in [
        (&agent_id, json!(["artifacts.write"])),
        (&agent_id, json!(["artifacts.write"])),
        (&agent_id, json!(["artifacts.read", "artifacts.delete"])),
        (&owner_id, json!(["artifacts.write", "artifacts.delete"])),
    ] {
        let token = human(
            format!("{prefix}/credentials"),
            json!({
                "principal_id": principal,
                "authority": { "scopes": scopes },
                "expires_at": expires
            }),
        )
        .await;
        tokens.push(text(&token["token"]));
    }
    let [agent, sibling, reader, owner] = [&tokens[0], &tokens[1], &tokens[2], &tokens[3]];

    let post = |token: &str, path: String, key: Uuid, body: String| {
        hub.client
            .post(format!("{}{prefix}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", key.to_string())
            .body(body)
            .send()
    };
    let sha = hex(&Sha256::digest(b"body"));
    let intent = || {
        json!({
            "project_id": project,
            "name": "au-file.txt",
            "media_type": "text/plain",
            "size_bytes": "4",
            "sha256": sha
        })
    };
    let start = |token: &str| {
        let path = "/artifact-uploads".to_owned();
        post(token, path, Uuid::new_v4(), intent().to_string())
    };
    let upload = |token: &str| {
        let request = start(token);
        async move {
            let made = json_at(request.await.unwrap(), StatusCode::CREATED).await;
            text(&made["upload_id"])
        }
    };
    let stage = |token: &str, upload: &str, bytes: &'static str| {
        hub.client
            .put(format!(
                "{}{prefix}/artifact-uploads/{upload}/content",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/octet-stream")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .body(bytes)
            .send()
    };
    let publish = |token: &str, upload: &str| {
        let path = format!("/artifact-uploads/{upload}/publish");
        post(token, path, Uuid::new_v4(), "{}".to_owned())
    };
    let abort_as = |token: &str, upload: &str, key: Uuid, reason: &str| {
        let path = format!("/artifact-uploads/{upload}/abort");
        post(token, path, key, json!({ "reason": reason }).to_string())
    };
    let abort = |token: &str, upload: &str| abort_as(token, upload, Uuid::new_v4(), "au-reason");
    // A successful abort has no body, and says whether it is a replay.
    let gone = |response: reqwest::Response, replay: bool| async move {
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(response.headers().contains_key("x-request-id"));
        assert_eq!(
            response.headers().get("idempotent-replay").is_some(),
            replay
        );
        assert!(response.bytes().await.unwrap().is_empty());
    };
    let refused = |response: reqwest::Response, status: StatusCode, code: &'static str| async move {
        let mut failed = json_at(response, status).await;
        assert_eq!(failed["error"]["code"], code);
        failed["error"]
            .as_object_mut()
            .unwrap()
            .remove("request_id")
            .unwrap();
        failed
    };
    let conflict = StatusCode::CONFLICT;
    let status_of = |token: &str, upload: &str| {
        let request = hub
            .client
            .get(format!("{}{prefix}/artifact-uploads/{upload}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token}"))
            .send();
        async move {
            let read = json_at(request.await.unwrap(), StatusCode::OK).await;
            assert_eq!(read.as_object().unwrap().len(), 5);
            text(&read["status"])
        }
    };
    // Everything a refused request could have touched.
    let state = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT concat(
                (SELECT string_agg(a::text, ';' ORDER BY a.artifact_id)
                 FROM aw.artifacts a WHERE a.workspace_id = $1),
                (SELECT string_agg(u::text, ';' ORDER BY u.upload_id)
                 FROM aw.artifact_uploads u WHERE u.workspace_id = $1),
                (SELECT string_agg(v::text, ';' ORDER BY v.artifact_version_id)
                 FROM aw.artifact_versions v WHERE v.workspace_id = $1),
                (SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.outbox_events WHERE workspace_id = $1), ' ',
                (SELECT count(*) FROM aw.operations WHERE workspace_id = $1))",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let events = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM aw.outbox_events WHERE workspace_id = $1",
        )
        .bind(ws_uuid)
        .fetch_one(admin)
        .await
        .unwrap()
    };
    let staged_file = |upload: &str| root.join(format!("staging/{workspace}/{upload}.part"));

    // Four open uploads use up the personal quota. One of them holds bytes.
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(upload(agent).await);
    }
    let [target, staged, rotated, overdue] = [&open[0], &open[1], &open[2], &open[3]];
    json_at(stage(agent, staged, "body").await.unwrap(), StatusCode::OK).await;
    refused(start(agent).await.unwrap(), conflict, "quota_blocked").await;

    // Refusals change nothing and leave the key free.
    let key = Uuid::new_v4();
    let before = state().await;
    let long = "r".repeat(1001);
    for body in [
        "{}".to_owned(),
        "[\"au-reason\"]".to_owned(),
        json!({ "reason": null }).to_string(),
        json!({ "reason": "" }).to_string(),
        json!({ "reason": "au\nreason" }).to_string(),
        json!({ "reason": long }).to_string(),
        json!({ "reason": "au-reason", "expected_revision": "1" }).to_string(),
    ] {
        let path = format!("/artifact-uploads/{target}/abort");
        let failed = post(agent, path, key, body).await.unwrap();
        refused(failed, StatusCode::BAD_REQUEST, "invalid_request").await;
    }
    let unknown = Uuid::new_v4().to_string();
    let forbidden = StatusCode::FORBIDDEN;
    for id in [target, &unknown] {
        let denied = abort_as(reader, id, key, "au-reason").await.unwrap();
        refused(denied, forbidden, "permission_denied").await;
    }
    // The workspace owner may write to the project, but did not start this upload.
    let foreign = abort_as(owner, target, key, "au-reason").await.unwrap();
    let foreign = refused(foreign, StatusCode::NOT_FOUND, "not_found").await;
    let absent = abort_as(agent, &unknown, key, "au-reason").await.unwrap();
    let absent = refused(absent, StatusCode::NOT_FOUND, "not_found").await;
    assert_eq!(foreign, absent);
    assert_eq!(state().await, before);

    // An abort gives the slot back, says why in the audit and announces nothing.
    let quiet = events().await;
    gone(
        abort_as(agent, target, key, "au-reason").await.unwrap(),
        false,
    )
    .await;
    assert_eq!(status_of(agent, target).await, "aborted");
    let recorded: (String, Option<String>, bool, i64, i64) = sqlx::query_as(
        "SELECT u.state, u.failure_code, u.finished_at IS NOT NULL, a.revision::bigint,
                (SELECT count(*) FROM aw.audit_records r
                 WHERE r.workspace_id = u.workspace_id AND r.operation_id = $2
                   AND r.target_type = 'artifact' AND r.target_id = a.artifact_id
                   AND r.project_id = a.project_id AND r.action = 'artifacts.write'
                   AND r.result = 'succeeded' AND r.reason = 'au-reason')
         FROM aw.artifact_uploads u
         JOIN aw.artifacts a USING (workspace_id, artifact_id)
         WHERE u.upload_id = $1",
    )
    .bind(uuid(target))
    .bind(key)
    .fetch_one(admin)
    .await
    .unwrap();
    let aborted = Some("aborted".to_owned());
    assert_eq!(recorded, ("failed".to_owned(), aborted, true, 1, 1));
    assert_eq!(events().await, quiet);
    let reused_slot = json_at(start(agent).await.unwrap(), StatusCode::CREATED).await;
    let reused_slot = text(&reused_slot["upload_id"]);
    refused(start(agent).await.unwrap(), conflict, "quota_blocked").await;

    // The same key repeats the answer, for the creator only. A new key finds it finished.
    let before = state().await;
    let again = abort_as(agent, target, key, "au-reason").await.unwrap();
    gone(again, true).await;
    let denied = abort_as(reader, target, key, "au-reason").await.unwrap();
    refused(denied, forbidden, "permission_denied").await;
    let foreign = abort_as(owner, target, key, "au-reason").await.unwrap();
    refused(foreign, StatusCode::NOT_FOUND, "not_found").await;
    for (id, reason) in [(target, "au-other"), (staged, "au-reason")] {
        let reused = abort_as(agent, id, key, reason).await.unwrap();
        refused(reused, conflict, "idempotency_conflict").await;
    }
    for late in [
        abort(agent, target).await,
        stage(agent, target, "body").await,
        publish(agent, target).await,
    ] {
        refused(late.unwrap(), conflict, "upload_state_conflict").await;
    }
    assert_eq!(state().await, before);
    assert!(!staged_file(target).exists());

    // Staged bytes cannot be published any more, and wait for the storage cleanup.
    gone(abort(agent, staged).await.unwrap(), false).await;
    assert_eq!(status_of(agent, staged).await, "aborted");
    let before = state().await;
    for late in [
        stage(agent, staged, "body").await,
        publish(agent, staged).await,
    ] {
        refused(late.unwrap(), conflict, "upload_state_conflict").await;
    }
    assert_eq!(state().await, before);
    assert!(staged_file(staged).exists());

    // Like staging and publishing, this follows the creator and not one credential.
    gone(abort(sibling, rotated).await.unwrap(), false).await;
    assert_eq!(status_of(agent, rotated).await, "aborted");
    // An overdue upload still holds its slot, so it can be given up as well.
    sqlx::query(
        "UPDATE aw.artifact_uploads
         SET created_at = clock_timestamp() - interval '2 days',
             expires_at = clock_timestamp() - interval '1 day'
         WHERE upload_id = $1",
    )
    .bind(uuid(overdue))
    .execute(admin)
    .await
    .unwrap();
    assert_eq!(status_of(agent, overdue).await, "expired");
    gone(abort(agent, overdue).await.unwrap(), false).await;
    assert_eq!(status_of(agent, overdue).await, "aborted");

    // A finished upload keeps its own outcome: a failure is not turned into an abort.
    let broken = upload(agent).await;
    let mismatch = stage(agent, &broken, "nope").await.unwrap();
    refused(
        mismatch,
        StatusCode::UNPROCESSABLE_ENTITY,
        "integrity_mismatch",
    )
    .await;
    let done = upload(agent).await;
    json_at(stage(agent, &done, "body").await.unwrap(), StatusCode::OK).await;
    json_at(publish(agent, &done).await.unwrap(), StatusCode::CREATED).await;
    let closed = upload(owner).await;
    let closed_artifact: String = sqlx::query_scalar(
        "SELECT artifact_id::text FROM aw.artifact_uploads WHERE upload_id = $1",
    )
    .bind(uuid(&closed))
    .fetch_one(admin)
    .await
    .unwrap();
    let path = format!("/artifacts/{closed_artifact}/archive");
    let body = json!({ "expected_revision": "1", "reason": "au-reason" }).to_string();
    let archived = post(owner, path, Uuid::new_v4(), body).await.unwrap();
    json_at(archived, StatusCode::OK).await;
    let before = state().await;
    for (token, id) in [(agent, &broken), (agent, &done), (owner, &closed)] {
        let late = abort(token, id).await.unwrap();
        refused(late, conflict, "upload_state_conflict").await;
    }
    assert_eq!(state().await, before);
    assert_eq!(status_of(agent, &broken).await, "failed");
    assert_eq!(status_of(agent, &done).await, "published");

    // A browser session gives up its own upload.
    let own = human(format!("{prefix}/artifact-uploads"), intent()).await;
    let own = text(&own["upload_id"]);
    let response = hub
        .client
        .post(format!("{}{prefix}/artifact-uploads/{own}/abort", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Origin", ORIGIN)
        .header("Cookie", cookie)
        .header("X-AW-CSRF", csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({ "reason": "au-reason" }))
        .send()
        .await
        .unwrap();
    gone(response, false).await;

    // Requests that wait for the workspace clock together are decided in turn.
    let queued = |wanted: i64| async move {
        let waiting = async {
            loop {
                let blocked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE wait_event_type = 'Lock' AND query LIKE '%aw.workspace_clocks%'",
                )
                .fetch_one(admin)
                .await
                .unwrap();
                if blocked >= wanted {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), waiting).await.unwrap();
    };
    let created = StatusCode::CREATED;
    for (rival, abort_first, aborting, acting, left) in [
        ("stage", true, StatusCode::NO_CONTENT, conflict, "aborted"),
        (
            "stage",
            false,
            StatusCode::NO_CONTENT,
            StatusCode::OK,
            "aborted",
        ),
        ("publish", true, StatusCode::NO_CONTENT, conflict, "aborted"),
        ("publish", false, conflict, created, "published"),
        ("abort", true, StatusCode::NO_CONTENT, conflict, "aborted"),
    ] {
        let raced = upload(agent).await;
        if rival == "publish" {
            json_at(stage(agent, &raced, "body").await.unwrap(), StatusCode::OK).await;
        }
        let mut held = admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
            .bind(ws_uuid)
            .execute(&mut *held)
            .await
            .unwrap();
        // The second request is sent only once the first one waits.
        let giving_up = async {
            if !abort_first {
                queued(1).await;
            }
            abort(agent, &raced).await.unwrap()
        };
        let other = async {
            if abort_first {
                queued(1).await;
            }
            match rival {
                "stage" => stage(agent, &raced, "body").await,
                "publish" => publish(agent, &raced).await,
                _ => abort(sibling, &raced).await,
            }
            .unwrap()
        };
        let release = async {
            queued(2).await;
            held.commit().await.unwrap();
        };
        let (gave_up, acted, ()) = tokio::join!(giving_up, other, release);
        let what = format!("{rival} {abort_first}");
        assert_eq!(gave_up.status(), aborting, "{what}");
        assert_eq!(acted.status(), acting, "{what}");
        for lost in [gave_up, acted] {
            if lost.status() == conflict {
                refused(lost, conflict, "upload_state_conflict").await;
            }
        }
        assert_eq!(status_of(agent, &raced).await, left, "{what}");
        let versions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM aw.artifact_versions WHERE upload_id = $1")
                .bind(uuid(&raced))
                .fetch_one(admin)
                .await
                .unwrap();
        assert_eq!(versions, i64::from(left == "published"), "{what}");
    }

    // Losing the grant hides the upload from its creator, a replay included. So does an
    // abort that was already waiting when the grant went.
    let mut held = admin.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1 FOR UPDATE")
        .bind(ws_uuid)
        .execute(&mut *held)
        .await
        .unwrap();
    let revoke = async {
        queued(1).await;
        sqlx::query(
            "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
             WHERE project_id = $1 AND principal_id = $2",
        )
        .bind(uuid(&project))
        .bind(uuid(&agent_id))
        .execute(&mut *held)
        .await
        .unwrap();
        held.commit().await.unwrap();
    };
    let (late, ()) = tokio::join!(abort(agent, &reused_slot), revoke);
    refused(late.unwrap(), StatusCode::NOT_FOUND, "not_found").await;
    let before = state().await;
    let again = abort_as(agent, target, key, "au-reason").await.unwrap();
    refused(again, StatusCode::NOT_FOUND, "not_found").await;
    assert_eq!(state().await, before);
    let left: String =
        sqlx::query_scalar("SELECT state FROM aw.artifact_uploads WHERE upload_id = $1")
            .bind(uuid(&reused_slot))
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(left, "pending");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
