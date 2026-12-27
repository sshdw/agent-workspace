//! Git, review, and external-operation integration.
//! Ignored unless the disposable foundation database is configured.

use std::{
    env,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::Once,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, postgres::PgPoolOptions};
use tokio::time::timeout;
use uuid::Uuid;

const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ORIGIN: &str = "https://hub.example.test";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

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

async fn invalid_collection_path(response: reqwest::Response) {
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-aw-version"], "1.0");
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        Uuid::parse_str(&request_id).unwrap().to_string(),
        request_id
    );
    assert_eq!(
        json_at(response, StatusCode::BAD_REQUEST).await,
        json!({"error": {
            "code": "invalid_request",
            "message": "The request is malformed.",
            "request_id": request_id,
        }})
    );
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

fn stamp_from_unix(unix: u64) -> String {
    const DAY: u64 = 86_400;
    let days = unix / DAY;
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
    let sod = unix % DAY;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000000Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn expiry() -> String {
    stamp_from_unix(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 7 * 86_400,
    )
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn git_reviews_product_path() {
    let fixture = env::var(ADMIN_DSN).expect("provide the dedicated disposable test database URL");
    let url = reqwest::Url::parse(&fixture).unwrap();
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(url.path(), "/aw_foundation_test");
    assert_eq!(url.username(), "aw_foundation_admin");
    assert_eq!(url.query(), Some("sslmode=disable"));
    let mut maintenance_url = url.clone();
    maintenance_url.set_path("/postgres");
    let maintenance = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect(maintenance_url.as_str())
        .await
        .unwrap();
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'aw_foundation_test' AND pid <> pg_backend_pid()").execute(&maintenance).await.unwrap();
    sqlx::query("DROP DATABASE IF EXISTS aw_foundation_test WITH (FORCE)")
        .execute(&maintenance)
        .await
        .unwrap();
    sqlx::query("CREATE DATABASE aw_foundation_test")
        .execute(&maintenance)
        .await
        .unwrap();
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
         GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter, aw.nonnegative_amount
            TO {runtime_role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO {runtime_role};",
    );
    sqlx::raw_sql(AssertSqlSafe(privileges))
        .execute(&admin)
        .await
        .expect("grant disposable runtime access");

    let setup_secret = random_secret();
    let owner_password = random_secret();
    let hub = Hub::launch(runtime_url.as_str(), &setup_secret).await;
    let created = hub.client.post(format!("{}/v1/auth/bootstrap", hub.base))
        .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Origin", ORIGIN)
        .json(&json!({"setup_secret": setup_secret, "email": "owner@example.test", "password": owner_password, "display_name": "Owner", "workspace_name": "Git"}))
        .send().await.unwrap();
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
    let project = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/projects", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"name": "Git", "visibility": "workspace", "review_policy": {}}))
        .send()
        .await
        .unwrap();
    let project_id = json_at(project, StatusCode::CREATED).await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let repository_id = Uuid::new_v4();
    sqlx::query("INSERT INTO aw.repositories (workspace_id, repository_id, name, revision) VALUES ($1, $2, 'git', 1)")
        .bind(Uuid::parse_str(&workspace).unwrap()).bind(repository_id).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO aw.project_repositories (workspace_id, project_id, repository_id) VALUES ($1, $2, $3)")
        .bind(Uuid::parse_str(&workspace).unwrap()).bind(Uuid::parse_str(&project_id).unwrap()).bind(repository_id)
        .execute(&admin).await.unwrap();

    let human = |path: String, body: Value, status: StatusCode| {
        let cookie = cookie.clone();
        let csrf = csrf.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        async move {
            let response = client
                .post(format!("{base}{path}"))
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
    };

    let reported = human(
        format!("/v1/workspaces/{workspace}/git/links"),
        json!({"kind": "commit", "repository_id": repository_id, "summary": "reported commit", "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
        StatusCode::CREATED,
    ).await;
    assert_eq!(reported["state"], "reported");
    assert_eq!(reported["revision"], "1");
    assert_eq!(reported["kind"], "commit");
    let link_id = reported["git_link_id"].as_str().unwrap();
    let verified = human(
        format!("/v1/workspaces/{workspace}/git/links/{link_id}/verify"),
        json!({"expected_revision": "1", "outcome": "confirmed", "reason": "caller supplied evidence", "evidence": [{"kind": "artifact", "id": Uuid::new_v4().to_string()}]}),
        StatusCode::OK,
    ).await;
    assert_eq!(verified["state"], "verified");
    assert_eq!(verified["revision"], "1");
    let read = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/git/links/{link_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(json_at(read, StatusCode::OK).await["state"], "verified");
    let rejected = human(
        format!("/v1/workspaces/{workspace}/git/links"),
        json!({"kind": "review", "repository_id": repository_id, "summary": "not a git link"}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(rejected["error"]["code"], "invalid_reference");

    let mut trees = Vec::new();
    for _ in 0..3 {
        let worktree_id = Uuid::new_v4();
        let reported_tree = human(
            format!("/v1/workspaces/{workspace}/git/links"),
            json!({"kind": "worktree", "repository_id": repository_id, "summary": "observed worktree", "worktree": {"repository_id": repository_id, "worktree_id": worktree_id, "branch": "refs/heads/main", "commit": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}),
            StatusCode::CREATED,
        ).await;
        assert_eq!(reported_tree["kind"], "worktree");
        assert_eq!(reported_tree["state"], "reported");
        assert_eq!(reported_tree["revision"], "1");
        trees.push(worktree_id);
    }
    for tree in &trees[..2] {
        let verified_tree = human(
            format!("/v1/workspaces/{workspace}/git/links/{tree}/verify"),
            json!({"expected_revision": "1", "outcome": "confirmed", "reason": "authorized worktree evidence", "evidence": [{"kind": "artifact", "id": Uuid::new_v4().to_string()}]}),
            StatusCode::OK,
        ).await;
        assert_eq!(verified_tree["state"], "verified");
    }

    async fn agent(
        hub: &Hub,
        cookie: &str,
        csrf: &str,
        workspace: &str,
        name: &str,
    ) -> (String, String, String) {
        let created = hub
            .client
            .post(format!("{}/v1/workspaces/{workspace}/agents", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({"display_name": name}))
            .send()
            .await
            .unwrap();
        let agent_id = json_at(created, StatusCode::CREATED).await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let issued = hub.client.post(format!("{}/v1/workspaces/{workspace}/credentials", hub.base))
            .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Origin", ORIGIN)
            .header("Cookie", cookie).header("X-AW-CSRF", csrf)
            .json(&json!({"principal_id": agent_id, "authority": {"scopes": ["workspace.read", "agents.session", "tasks.read", "tasks.update", "tasks.claim", "tasks.result", "tasks.review", "git.read"]}, "expires_at": expiry()}))
            .send().await.unwrap();
        let token = json_at(issued, StatusCode::CREATED).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let opened = hub.client.post(format!("{}/v1/workspaces/{workspace}/agents/{agent_id}/sessions", hub.base))
            .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token}"))
            .json(&json!({"negotiation": {"client_kind": "cli", "client_version": "0.1.0", "versions": ["1.0"], "capabilities": ["tasks.claim"]}}))
            .send().await.unwrap();
        let session = json_at(opened, StatusCode::CREATED).await["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        (token, session, agent_id)
    }
    let (token_a, session_a, agent_a) = agent(&hub, &cookie, &csrf, &workspace, "A").await;
    let (token_b, session_b, _) = agent(&hub, &cookie, &csrf, &workspace, "B").await;

    async fn make_task(
        hub: &Hub,
        cookie: &str,
        csrf: &str,
        workspace: &str,
        project_id: &str,
        title: &str,
        critical: bool,
    ) -> String {
        let response = hub.client.post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
            .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Origin", ORIGIN)
            .header("Cookie", cookie).header("X-AW-CSRF", csrf).header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({"project_id": project_id, "title": title, "description": title, "priority": 0, "acceptance_criteria": ["recorded"], "review_policy": {"require_review": true, "allowed_reviewer_kinds": ["human"], "required_check_ids": [], "critical": critical}}))
            .send().await.unwrap();
        json_at(response, StatusCode::CREATED).await["task_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    let same = make_task(&hub, &cookie, &csrf, &workspace, &project_id, "Same", false).await;
    let other = make_task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Other",
        false,
    )
    .await;
    let distinct = make_task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Distinct",
        false,
    )
    .await;
    let unknown = make_task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Unknown",
        false,
    )
    .await;
    let reviewed = make_task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        &project_id,
        "Reviewed",
        true,
    )
    .await;

    let resource = |tree: Uuid| json!({"repository_id": repository_id, "kind": "file", "path": "src/lib.rs", "access": "exclusive", "worktree_id": tree});
    let claim = |task: String, token: String, session: String, tree: Uuid| {
        let workspace = workspace.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        async move {
            client.post(format!("{base}/v1/workspaces/{workspace}/tasks/{task}/claim"))
                .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token}"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({"expected_revision": "1", "session_id": session, "resource_set": [resource(tree)]}))
                .send().await.unwrap()
        }
    };
    let first = json_at(
        claim(same.clone(), token_a.clone(), session_a.clone(), trees[0]).await,
        StatusCode::OK,
    )
    .await;
    assert!(first["warnings"].as_array().unwrap().is_empty());
    let blocked = json_at(
        claim(other, token_b.clone(), session_b.clone(), trees[0]).await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(blocked["error"]["code"], "resource_conflict");
    let same_assessment: String =
        sqlx::query_scalar("SELECT assessment FROM aw.resource_conflicts WHERE conflict_id = $1")
            .bind(
                Uuid::parse_str(blocked["error"]["details"]["conflict_id"].as_str().unwrap())
                    .unwrap(),
            )
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(same_assessment, "block");
    let warned = json_at(
        claim(distinct, token_b.clone(), session_b.clone(), trees[1]).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(warned["warnings"][0]["state"], "warning");
    let indeterminate = json_at(
        claim(
            unknown.clone(),
            token_a.clone(),
            session_a.clone(),
            trees[2],
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(indeterminate["error"]["code"], "resource_conflict");
    let unknown_assessment: String =
        sqlx::query_scalar("SELECT assessment FROM aw.resource_conflicts WHERE conflict_id = $1")
            .bind(
                Uuid::parse_str(
                    indeterminate["error"]["details"]["conflict_id"]
                        .as_str()
                        .unwrap(),
                )
                .unwrap(),
            )
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(unknown_assessment, "indeterminate");

    let lost = human(
        format!("/v1/workspaces/{workspace}/git/operations"),
        json!({"action": "create_branch", "repository_id": repository_id, "reason": "open a branch", "target_ref": "refs/heads/lost"}),
        StatusCode::CREATED,
    ).await;
    assert_eq!(lost["state"], "intent");
    let lost_id = lost["external_operation_id"].as_str().unwrap().to_owned();
    let submitted = human(
        format!("/v1/workspaces/{workspace}/git/operations/{lost_id}/submit"),
        json!({"expected_revision": "1"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(submitted["state"], "submitted");
    let unknown_effect = human(
        format!("/v1/workspaces/{workspace}/git/operations/{lost_id}/reconcile"),
        json!({"expected_revision": "2", "outcome": "unknown", "reason": "lost acknowledgement"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(unknown_effect["state"], "unknown");
    let refused = human(
        format!("/v1/workspaces/{workspace}/git/operations"),
        json!({"action": "create_branch", "repository_id": repository_id, "reason": "do not dispatch again", "target_ref": "refs/heads/lost"}),
        StatusCode::CONFLICT,
    ).await;
    assert_eq!(refused["error"]["code"], "external_outcome_unknown");
    let confirmed = human(
        format!("/v1/workspaces/{workspace}/git/operations"),
        json!({"action": "create_branch", "repository_id": repository_id, "reason": "another branch", "target_ref": "refs/heads/ok"}),
        StatusCode::CREATED,
    ).await;
    let confirmed_id = confirmed["external_operation_id"].as_str().unwrap();
    human(
        format!("/v1/workspaces/{workspace}/git/operations/{confirmed_id}/submit"),
        json!({"expected_revision": "1"}),
        StatusCode::OK,
    )
    .await;
    let confirmed = human(
        format!("/v1/workspaces/{workspace}/git/operations/{confirmed_id}/reconcile"),
        json!({"expected_revision": "2", "outcome": "confirmed", "reason": "caller observed the branch", "evidence": [{"kind": "artifact", "id": Uuid::new_v4().to_string()}]}),
        StatusCode::OK,
    ).await;
    assert_eq!(confirmed["state"], "confirmed");
    let failed = human(
        format!("/v1/workspaces/{workspace}/git/operations"),
        json!({"action": "create_pull_request", "repository_id": repository_id, "reason": "open a request", "target_ref": "refs/heads/no"}),
        StatusCode::CREATED,
    ).await;
    let failed_id = failed["external_operation_id"].as_str().unwrap();
    human(
        format!("/v1/workspaces/{workspace}/git/operations/{failed_id}/submit"),
        json!({"expected_revision": "1"}),
        StatusCode::OK,
    )
    .await;
    let failed = human(
        format!("/v1/workspaces/{workspace}/git/operations/{failed_id}/reconcile"),
        json!({"expected_revision": "2", "outcome": "failed", "reason": "the caller saw no change"}),
        StatusCode::OK,
    ).await;
    assert_eq!(failed["state"], "failed");
    // List the persisted ledger through the real HTTP read fence. Optional
    // evidence IDs are not summaries: the operation grant does not disclose them.
    let base_ops = format!("/v1/workspaces/{workspace}/git/operations");
    let get = |path: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &cookie)
            .send()
    };
    let page = json_at(get(&base_ops).await.unwrap(), StatusCode::OK).await;
    let operations = page["items"].as_array().unwrap();
    assert_eq!(operations.len(), 3);
    for (id, state) in [
        (lost_id.as_str(), "unknown"),
        (confirmed_id, "confirmed"),
        (failed_id, "failed"),
    ] {
        let op = operations
            .iter()
            .find(|v| v["external_operation_id"] == id)
            .unwrap();
        assert_eq!(op["state"], state);
        assert_eq!(op["repository_id"], repository_id.to_string());
        assert!(op.get("evidence").is_none());
    }
    let filtered = format!("{base_ops}?project_id={project_id}&limit=1");
    let first = json_at(get(&filtered).await.unwrap(), StatusCode::OK).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = json_at(
        get(&format!("{filtered}&page_cursor={cursor}"))
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(first["items"][0], operations[0]);
    assert_eq!(next["items"][0], operations[1]);
    assert_eq!(
        json_at(
            get(&format!("{base_ops}?limit=1&page_cursor={cursor}"))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST
        )
        .await["error"]["code"],
        "cursor_invalid"
    );

    let bound = human(
        base_ops.clone(),
        json!({"action":"create_branch","repository_id":repository_id,
        "task_id":same,"reason":"task-bound intent","target_ref":"refs/heads/bound"}),
        StatusCode::CREATED,
    )
    .await;
    let task_ops = format!("{base_ops}?task_id={same}&project_id={project_id}");
    let task_page = json_at(get(&task_ops).await.unwrap(), StatusCode::OK).await;
    assert_eq!(task_page["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        task_page["items"][0]["external_operation_id"],
        bound["external_operation_id"]
    );
    assert_eq!(
        json_at(
            get(&format!("{base_ops}?task_id={}", Uuid::new_v4()))
                .await
                .unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );
    // An unsupported task-specific policy is not a disclosed task. Exercise
    // both the explicit filter and the ordinary unfiltered collection.
    sqlx::query("UPDATE aw.tasks SET task_scope=$2 WHERE workspace_id=$1 AND task_id=$3")
        .bind(Uuid::parse_str(&workspace).unwrap())
        .bind(json!({"unimplemented_scope":true}))
        .bind(Uuid::parse_str(&same).unwrap())
        .execute(&admin)
        .await
        .unwrap();
    assert_eq!(
        json_at(get(&task_ops).await.unwrap(), StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    assert_eq!(
        json_at(get(&base_ops).await.unwrap(), StatusCode::OK).await["items"],
        page["items"]
    );
    sqlx::query("UPDATE aw.tasks SET task_scope='{}'::jsonb WHERE workspace_id=$1 AND task_id=$2")
        .bind(Uuid::parse_str(&workspace).unwrap())
        .bind(Uuid::parse_str(&same).unwrap())
        .execute(&admin)
        .await
        .unwrap();

    let restricted = human(
        format!("/v1/workspaces/{workspace}/projects"),
        json!({"name":"Restricted Git","visibility":"restricted","review_policy":{}}),
        StatusCode::CREATED,
    )
    .await;
    let hidden_project = Uuid::parse_str(restricted["project_id"].as_str().unwrap()).unwrap();
    let hidden_repo = Uuid::new_v4();
    let ws = Uuid::parse_str(&workspace).unwrap();
    sqlx::query("INSERT INTO aw.repositories(workspace_id,repository_id,name,revision) VALUES($1,$2,'Restricted ledger fixture',1)")
        .bind(ws).bind(hidden_repo).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO aw.project_repositories(workspace_id,project_id,repository_id) VALUES($1,$2,$3)")
        .bind(ws).bind(hidden_project).bind(hidden_repo).execute(&admin).await.unwrap();
    let hidden_op = human(
        base_ops.clone(),
        json!({"action":"create_branch","repository_id":hidden_repo,
        "reason":"restricted intent","target_ref":"refs/heads/limited"}),
        StatusCode::CREATED,
    )
    .await;
    let restricted_path = format!("{base_ops}?project_id={hidden_project}");
    assert_eq!(
        json_at(get(&restricted_path).await.unwrap(), StatusCode::OK).await["items"][0]["external_operation_id"],
        hidden_op["external_operation_id"]
    );
    let owned_page = json_at(get(&restricted_path).await.unwrap(), StatusCode::OK).await;
    assert_eq!(
        owned_page["items"][0]["actor"]["principal_id"],
        bootstrap["identity"]["principal_id"]
    );
    assert!(owned_page["items"][0]["actor"].get("owner_id").is_none());
    let read_token = human(
        format!("/v1/workspaces/{workspace}/credentials"),
        json!({"principal_id":agent_a,"authority":{"scopes":["git.read"]},"expires_at":expiry()}),
        StatusCode::CREATED,
    )
    .await;
    let read_auth = format!("Bearer {}", read_token["token"].as_str().unwrap());

    // The project repository read has its own bounded cursor and projection.
    let second_repo = Uuid::new_v4();
    let archived_repo = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.repositories
             (workspace_id, repository_id, name, revision, external_identity, archived_at)
         VALUES ($1, $2, 'second', 2, 'https://private.example.test/repository', NULL),
                ($1, $3, 'archived', 1, NULL, now())",
    )
    .bind(ws)
    .bind(second_repo)
    .bind(archived_repo)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.project_repositories (workspace_id, project_id, repository_id)
         VALUES ($1, $2, $3), ($1, $2, $4)",
    )
    .bind(ws)
    .bind(Uuid::parse_str(&project_id).unwrap())
    .bind(second_repo)
    .bind(archived_repo)
    .execute(&admin)
    .await
    .unwrap();
    let repos =
        |project: &str| format!("/v1/workspaces/{workspace}/projects/{project}/repositories");
    let repo_path = repos(&project_id);
    let first_path = format!("{repo_path}?limit=1");
    let response = get(&first_path).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let first = json_at(response, StatusCode::OK).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let next_path = format!("{first_path}&page_cursor={cursor}");
    let next = json_at(get(&next_path).await.unwrap(), StatusCode::OK).await;
    let mut expected = [
        (repository_id, "git", "1", None),
        (
            second_repo,
            "second",
            "1",
            Some("https://private.example.test/repository"),
        ),
    ];
    expected.sort_by_key(|(id, _, _, _)| *id);
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(id, name, revision, remote_url)| {
            let mut item = json!({"repository_id":id,"project_id":project_id,"name":name,
                "revision":revision,"status":"active"});
            if let Some(remote_url) = remote_url {
                item["remote_url"] = json!(remote_url);
            }
            item
        })
        .collect();
    assert_eq!(first, json!({"items":[expected[0]],"next_cursor":cursor}));
    assert_eq!(next, json!({"items":[expected[1]],"next_cursor":null}));
    assert_eq!(
        json_at(get(&repo_path).await.unwrap(), StatusCode::OK).await,
        json!({"items":expected,"next_cursor":null})
    );
    let hidden_repo_path = repos(&hidden_project.to_string());
    assert_eq!(
        json_at(
            get(&format!("{hidden_repo_path}?limit=1&page_cursor={cursor}"))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST
        )
        .await["error"]["code"],
        "cursor_invalid"
    );
    assert_eq!(
        json_at(
            get(&repos(&Uuid::new_v4().to_string())).await.unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );

    let projects_only = human(
        format!("/v1/workspaces/{workspace}/credentials"),
        json!({"principal_id":agent_a,"authority":{"scopes":["projects.read"]},"expires_at":expiry()}),
        StatusCode::CREATED,
    )
    .await;
    let both_reads = human(
        format!("/v1/workspaces/{workspace}/credentials"),
        json!({"principal_id":agent_a,"authority":{"scopes":["projects.read","git.read"]},"expires_at":expiry()}),
        StatusCode::CREATED,
    )
    .await;
    let bearer_get = |path: &str, auth: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", auth)
            .send()
    };
    let projects_auth = format!("Bearer {}", projects_only["token"].as_str().unwrap());
    for auth in [&read_auth, &projects_auth] {
        assert_eq!(
            json_at(
                bearer_get(&repo_path, auth).await.unwrap(),
                StatusCode::FORBIDDEN
            )
            .await["error"]["code"],
            "permission_denied"
        );
    }
    let combined_auth = format!("Bearer {}", both_reads["token"].as_str().unwrap());
    assert_eq!(
        json_at(
            bearer_get(&repo_path, &combined_auth).await.unwrap(),
            StatusCode::OK
        )
        .await,
        json!({"items":expected,"next_cursor":null})
    );
    for (path, status, code) in [
        (&hidden_repo_path, StatusCode::NOT_FOUND, "not_found"),
        (&next_path, StatusCode::BAD_REQUEST, "cursor_invalid"),
    ] {
        assert_eq!(
            json_at(bearer_get(path, &combined_auth).await.unwrap(), status).await["error"]["code"],
            code
        );
    }

    let read_as_agent = |path: &str| {
        hub.client
            .get(format!("{}{path}", hub.base))
            .header("X-AW-Version", "1.0")
            .header("Authorization", &read_auth)
            .send()
    };
    let until_project_grant = json_at(
        read_as_agent(&restricted_path).await.unwrap(),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(until_project_grant["error"]["code"], "not_found");
    let grant_path = format!("/v1/workspaces/{workspace}/projects/{hidden_project}/grants");
    let grant_to_agent = || {
        human(
            grant_path.clone(),
            json!({"principal_id":agent_a,"authority":{"scopes":["git.read"]}}),
            StatusCode::CREATED,
        )
    };
    let agent_grant = grant_to_agent().await;
    assert_eq!(
        json_at(get(&next_path).await.unwrap(), StatusCode::CONFLICT).await["error"]["code"],
        "scope_changed"
    );
    let masked = json_at(
        read_as_agent(&restricted_path).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    let listed = masked["items"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0]["external_operation_id"],
        hidden_op["external_operation_id"]
    );
    assert!(listed[0]["actor"].is_null());
    assert!(
        !masked
            .to_string()
            .contains(bootstrap["identity"]["principal_id"].as_str().unwrap())
    );
    let unfiltered = json_at(read_as_agent(&base_ops).await.unwrap(), StatusCode::OK).await;
    assert!(
        unfiltered["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["actor"].is_null())
    );
    assert!(
        !unfiltered
            .to_string()
            .contains(bound["external_operation_id"].as_str().unwrap())
    );
    assert_eq!(
        json_at(
            read_as_agent(&task_ops).await.unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );
    human(
        format!(
            "{grant_path}/{}/revoke",
            agent_grant["project_grant_id"].as_str().unwrap()
        ),
        json!({"expected_revision":"1","reason":"reader lost one grant"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        json_at(
            read_as_agent(&restricted_path).await.unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );
    grant_to_agent().await;
    assert_eq!(
        json_at(
            read_as_agent(&restricted_path).await.unwrap(),
            StatusCode::OK
        )
        .await,
        masked
    );
    let grant: Uuid = sqlx::query_scalar(
        "SELECT grant_id FROM aw.project_grants WHERE workspace_id=$1 AND project_id=$2 AND principal_id=$3",
    )
    .bind(ws)
    .bind(hidden_project)
    .bind(Uuid::parse_str(bootstrap["identity"]["principal_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    human(
        format!("/v1/workspaces/{workspace}/projects/{hidden_project}/grants/{grant}/revoke"),
        json!({"expected_revision":"1","reason":"exercise current visibility"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        json_at(get(&restricted_path).await.unwrap(), StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    assert_eq!(
        json_at(
            read_as_agent(&restricted_path).await.unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );
    let visible = json_at(get(&base_ops).await.unwrap(), StatusCode::OK).await;
    assert!(
        !visible
            .to_string()
            .contains(hidden_op["external_operation_id"].as_str().unwrap())
    );
    let other = human(
        "/v1/workspaces".into(),
        json!({"name":"Unrelated ledger"}),
        StatusCode::CREATED,
    )
    .await;
    let other_ops = format!(
        "/v1/workspaces/{}/git/operations",
        other["workspace_id"].as_str().unwrap()
    );
    let other_repos = format!(
        "/v1/workspaces/{}/projects/{project_id}/repositories",
        other["workspace_id"].as_str().unwrap()
    );
    assert_eq!(
        json_at(get(&other_repos).await.unwrap(), StatusCode::NOT_FOUND).await["error"]["code"],
        "not_found"
    );
    assert_eq!(
        json_at(get(&other_ops).await.unwrap(), StatusCode::OK).await,
        json!({"items":[], "next_cursor":null})
    );
    assert_eq!(
        json_at(
            get(&format!("{other_ops}?project_id={project_id}"))
                .await
                .unwrap(),
            StatusCode::NOT_FOUND
        )
        .await["error"]["code"],
        "not_found"
    );

    for path in [
        &other_ops,
        &format!("/v1/workspaces/{}/git/operations", Uuid::new_v4()),
    ] {
        assert_eq!(
            json_at(read_as_agent(path).await.unwrap(), StatusCode::NOT_FOUND).await["error"]["code"],
            "not_found"
        );
    }
    let invalid = hub
        .client
        .get(format!("{}{other_ops}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {}", "0".repeat(64)))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(invalid, StatusCode::UNAUTHORIZED).await["error"]["code"],
        "invalid_credential"
    );

    let merge = human(
        format!("/v1/workspaces/{workspace}/git/operations"),
        json!({"action": "merge", "repository_id": repository_id, "reason": "task state is not authority"}),
        StatusCode::UNPROCESSABLE_ENTITY,
    ).await;
    assert_eq!(merge["error"]["code"], "invalid_reference");

    let claimed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{reviewed}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": "1", "session_id": session_a}))
        .send()
        .await
        .unwrap();
    let claimed = json_at(claimed, StatusCode::OK).await;
    let attempt = claimed["lease"]["attempt_id"].as_str().unwrap().to_owned();
    let lease = claimed["lease"]["lease_id"].as_str().unwrap().to_owned();
    let generation = claimed["lease"]["generation"].as_str().unwrap().to_owned();
    async fn context(hub: &Hub, workspace: &str, task: &str, token: &str) -> (String, String) {
        let response = hub
            .client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task}/context",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        let body = json_at(response, StatusCode::OK).await;
        (
            body["context_version"].as_str().unwrap().to_owned(),
            body["task_revision"].as_str().unwrap().to_owned(),
        )
    }
    let (context_version, revision) = context(&hub, &workspace, &reviewed, &token_a).await;
    let started = hub.client.post(format!("{}/v1/workspaces/{workspace}/tasks/{reviewed}/start", hub.base))
        .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "context_version": context_version, "ownership": {"attempt_id": attempt, "lease_id": lease, "generation": generation}}))
        .send().await.unwrap();
    json_at(started, StatusCode::OK).await;
    let (context_version, revision) = context(&hub, &workspace, &reviewed, &token_a).await;
    let published = hub.client.post(format!("{}/v1/workspaces/{workspace}/tasks/{reviewed}/results", hub.base))
        .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "summary": "version one", "context_version": context_version, "ownership": {"attempt_id": attempt, "lease_id": lease, "generation": generation}}))
        .send().await.unwrap();
    let result_v1 = json_at(published, StatusCode::CREATED).await["result_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (context_version, revision) = context(&hub, &workspace, &reviewed, &token_a).await;
    let requested = hub.client.post(format!("{}/v1/workspaces/{workspace}/tasks/{reviewed}/reviews", hub.base))
        .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "result_id": result_v1, "context_version": context_version, "ownership": {"attempt_id": attempt, "lease_id": lease, "generation": generation}}))
        .send().await.unwrap();
    let review = json_at(requested, StatusCode::CREATED).await;
    let review_id = review["review_id"].as_str().unwrap().to_owned();
    assert_eq!(review["validity"], "current");
    let task = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{reviewed}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_a}"))
        .send()
        .await
        .unwrap();
    let task_revision = json_at(task, StatusCode::OK).await["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let denied = hub.client.post(format!("{}/v1/workspaces/{workspace}/tasks/{reviewed}/reviews/{review_id}/submit", hub.base))
        .header("X-AW-Version", "1.0").header("Content-Type", "application/json").header("Authorization", format!("Bearer {token_a}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": "1", "expected_task_revision": task_revision, "result_id": result_v1, "verdict": "approved", "findings": "an agent cannot satisfy a human gate"}))
        .send().await.unwrap();
    assert_eq!(
        json_at(denied, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
    let reported_only = human(
        format!("/v1/workspaces/{workspace}/git/links"),
        json!({"kind": "commit", "repository_id": repository_id, "summary": "still reported", "commit": "cccccccccccccccccccccccccccccccccccccccc"}),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(reported_only["state"], "reported");
    let reported_link = reported_only["git_link_id"].as_str().unwrap();
    let unproven = human(
        format!("/v1/workspaces/{workspace}/tasks/{reviewed}/reviews/{review_id}/submit"),
        json!({"expected_revision": "1", "expected_task_revision": task_revision, "result_id": result_v1, "verdict": "approved", "findings": "reported git evidence is not verified", "evidence": [{"check_id": "build", "status": "verified", "link": {"kind": "git_link", "id": reported_link}}]}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(unproven["error"]["code"], "invalid_reference");
    let approved = human(
        format!("/v1/workspaces/{workspace}/tasks/{reviewed}/reviews/{review_id}/submit"),
        json!({"expected_revision": "1", "expected_task_revision": task_revision, "result_id": result_v1, "verdict": "approved", "findings": "human approval of result v1"}),
        StatusCode::OK,
    ).await;
    assert_eq!(approved["verdict"], "approved");
    assert_eq!(approved["kind"], "human");
    assert_eq!(approved["validity"], "current");
    let (context_version, revision) = context(&hub, &workspace, &reviewed, &token_a).await;
    let completed = human(
        format!("/v1/workspaces/{workspace}/tasks/{reviewed}/complete"),
        json!({"expected_revision": revision, "result_id": result_v1, "context_version": context_version}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(completed["status"], "done");

    // Both collection GETs must run in Product CI, including non-ready tasks
    // and completed verdicts. A successful empty page is not a substitute.
    let read = |workspace: &str, suffix: String| {
        hub.client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks{suffix}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Authorization", format!("Bearer {token_a}"))
            .send()
    };
    let tasks = read(&workspace, format!("?project_id={project_id}&status=done"))
        .await
        .unwrap();
    let tasks = json_at(tasks, StatusCode::OK).await;
    assert!(
        tasks["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["task_id"] == reviewed && row["status"] == "done")
    );
    let reviews = read(&workspace, format!("/{reviewed}/reviews"))
        .await
        .unwrap();
    let reviews = json_at(reviews, StatusCode::OK).await;
    let row = &reviews["items"][0];
    assert_eq!(row["review_id"], review_id);
    assert_eq!(row["result_id"], result_v1);
    assert_eq!(row["status"], "completed");
    assert_eq!(row["validity"], "current");
    assert_eq!(row["verdict"], "approved");
    assert_eq!(row["kind"], "human");
    assert!(row.get("evidence").is_none());

    // Both GETs use the contract error envelope for malformed decoded IDs,
    // including decode failures, not the router's default text response.
    let uppercase = "A0000000-0000-0000-0000-000000000000";
    let compact_workspace = workspace.replace('-', "");
    for id in ["not-a-uuid", "%FF", uppercase, &compact_workspace] {
        invalid_collection_path(read(id, String::new()).await.unwrap()).await;
        invalid_collection_path(read(id, format!("/{reviewed}/reviews")).await.unwrap()).await;
    }
    let compact_task = reviewed.replace('-', "");
    for id in ["not-a-uuid", "%FF", uppercase, &compact_task] {
        invalid_collection_path(read(&workspace, format!("/{id}/reviews")).await.unwrap()).await;
    }
    let own_created = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"project_id": project_id, "title": "Own", "description": "Own", "priority": 0, "acceptance_criteria": ["recorded"], "review_policy": {"require_review": true, "allowed_reviewer_kinds": ["agent"], "required_check_ids": [], "critical": false}}))
        .send()
        .await
        .unwrap();
    let own = json_at(own_created, StatusCode::CREATED).await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let claimed = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}/claim",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": "1", "session_id": session_b}))
        .send()
        .await
        .unwrap();
    let claimed = json_at(claimed, StatusCode::OK).await;
    let own_attempt = claimed["lease"]["attempt_id"].as_str().unwrap();
    let own_lease = claimed["lease"]["lease_id"].as_str().unwrap();
    let own_generation = claimed["lease"]["generation"].as_str().unwrap();
    let (context_version, revision) = context(&hub, &workspace, &own, &token_b).await;
    let started = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}/start",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "context_version": context_version, "ownership": {"attempt_id": own_attempt, "lease_id": own_lease, "generation": own_generation}}))
        .send()
        .await
        .unwrap();
    json_at(started, StatusCode::OK).await;
    let (context_version, revision) = context(&hub, &workspace, &own, &token_b).await;
    let published = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}/results",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "summary": "own result", "context_version": context_version, "ownership": {"attempt_id": own_attempt, "lease_id": own_lease, "generation": own_generation}}))
        .send()
        .await
        .unwrap();
    let own_result = json_at(published, StatusCode::CREATED).await["result_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (context_version, revision) = context(&hub, &workspace, &own, &token_b).await;
    let requested = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}/reviews",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": revision, "result_id": own_result, "context_version": context_version, "ownership": {"attempt_id": own_attempt, "lease_id": own_lease, "generation": own_generation}}))
        .send()
        .await
        .unwrap();
    let own_review = json_at(requested, StatusCode::CREATED).await["review_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Authorization", format!("Bearer {token_b}"))
        .send()
        .await
        .unwrap();
    let own_revision = json_at(task, StatusCode::OK).await["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let self_approval = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{own}/reviews/{own_review}/submit",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_b}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({"expected_revision": "1", "expected_task_revision": own_revision, "result_id": own_result, "verdict": "approved", "findings": "the result author cannot approve this result"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(self_approval, StatusCode::FORBIDDEN).await["error"]["code"],
        "permission_denied"
    );
    let external_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.external_operations WHERE task_id = $1")
            .bind(Uuid::parse_str(&reviewed).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(external_rows, 0);
}
