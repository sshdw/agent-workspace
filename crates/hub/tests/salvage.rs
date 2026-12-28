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
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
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

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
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

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Hub {
    _child: RunningChild,
    base: String,
    client: Client,
}

impl Hub {
    async fn launch(database: &str, artifacts: Option<&str>) -> Self {
        let mut cmd = command(&["serve"]);
        cmd.env(RUNTIME_DSN, database)
            .env(LISTEN_ADDR, "127.0.0.1:0")
            .env("AW_HUB_BOOTSTRAP_SECRET_DIGEST", bootstrap_digest())
            .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
            .env("AW_HUB_CSRF_HMAC_KEY", CSRF_KEY)
            .env("AW_HUB_DEPLOYMENT_INCARNATION", INCARNATION);
        if let Some(artifacts) = artifacts {
            cmd.env(ARTIFACT_ROOT, artifacts);
        }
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
    key: &str,
    body: Value,
) -> reqwest::Response {
    hub.client
        .post(format!("{}{path}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Origin", ORIGIN)
        .header("Cookie", cookie)
        .header("X-AW-CSRF", csrf)
        .header("Idempotency-Key", key)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn post_bearer(
    hub: &Hub,
    bearer: &str,
    path: &str,
    key: &str,
    body: Value,
) -> reqwest::Response {
    hub.client
        .post(format!("{}{path}", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {bearer}"))
        .header("Idempotency-Key", key)
        .json(&body)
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
            &Uuid::new_v4().to_string(),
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

async fn publish_artifact(
    hub: &Hub,
    workspace: &str,
    project_id: &str,
    cookie: &str,
    csrf: &str,
    name: &str,
    payload: &[u8],
) -> (String, String) {
    let sha = sha256_hex(payload);
    let upload = json_at(
        post_cookie(
            hub,
            cookie,
            csrf,
            &format!("/v1/workspaces/{workspace}/artifact-uploads"),
            &Uuid::new_v4().to_string(),
            json!({
                "project_id": project_id,
                "name": name,
                "media_type": "text/x-diff",
                "size_bytes": payload.len().to_string(),
                "sha256": sha
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let upload_id = upload["upload_id"].as_str().unwrap().to_owned();

    let staged = hub
        .client
        .put(format!(
            "{}/v1/workspaces/{workspace}/artifact-uploads/{upload_id}/content",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/octet-stream")
        .header("Origin", ORIGIN)
        .header("Cookie", cookie)
        .header("X-AW-CSRF", csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(staged.status(), StatusCode::OK);

    let published = json_at(
        post_cookie(
            hub,
            cookie,
            csrf,
            &format!("/v1/workspaces/{workspace}/artifact-uploads/{upload_id}/publish"),
            &Uuid::new_v4().to_string(),
            json!({}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let artifact_id = published["artifact_id"].as_str().unwrap().to_owned();
    let version_id = published["artifact_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (artifact_id, version_id)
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

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn salvage_quarantine_authz_idempotency_verified_accept_and_reject() {
    let _fixture = DATABASE_FIXTURE.lock().await;
    let (admin, runtime_url) = database_fixture().await;
    let root = TempRoot(env::temp_dir().join(format!("aw-salvage-{}", Uuid::new_v4())));
    fs::create_dir(&root.0).unwrap();
    let hub = Hub::launch(runtime_url.as_str(), Some(root.0.to_str().unwrap())).await;

    // 1. Bootstrap owner and workspace.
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
            "workspace_name": "Salvage WS"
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

    // 2. Invite a member (former worker), a viewer, and an admin (for restricted-project checks).
    let (worker_cookie, worker_csrf, _worker_id) = invite_user(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "worker@example.test",
        "member",
        "Worker",
    )
    .await;
    let (viewer_cookie, viewer_csrf, _viewer_id) = invite_user(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "viewer@example.test",
        "viewer",
        "Viewer",
    )
    .await;
    let (admin_cookie, admin_csrf, _admin_id) = invite_user(
        &hub,
        &workspace,
        &owner_cookie,
        &owner_csrf,
        "admin@example.test",
        "admin",
        "Admin",
    )
    .await;

    // 3. Create workspace-visible project + repository, plus a restricted project.
    let project_id = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects"),
            &Uuid::new_v4().to_string(),
            json!({ "name": "Core", "review_policy": {} }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let repo_uuid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO aw.repositories (workspace_id, repository_id, name, revision) VALUES ($1, $2, 'main-repo', 1)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(repo_uuid)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.project_repositories (workspace_id, project_id, repository_id) VALUES ($1, $2, $3)",
    )
    .bind(Uuid::parse_str(&workspace).unwrap())
    .bind(Uuid::parse_str(&project_id).unwrap())
    .bind(repo_uuid)
    .execute(&admin)
    .await
    .unwrap();
    let repo_id = repo_uuid.to_string();

    let restricted_project = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/projects"),
            &Uuid::new_v4().to_string(),
            json!({ "name": "Secret", "visibility": "restricted", "review_policy": {} }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["project_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. Create task, claim as worker, release lease -> creates recovery package.
    let task = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/tasks"),
            &Uuid::new_v4().to_string(),
            json!({
                "project_id": project_id,
                "title": "Salvageable task",
                "description": "Work that disconnects before finishing"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let task_id = task["task_id"].as_str().unwrap().to_owned();

    let claimed = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &format!("/v1/workspaces/{workspace}/tasks/{task_id}/claim"),
            &Uuid::new_v4().to_string(),
            json!({ "expected_revision": "1" }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let attempt_id = claimed["ownership"]["attempt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lease_id = claimed["ownership"]["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let generation = claimed["ownership"]["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    let claimed_rev = claimed["task"]["revision"].as_str().unwrap().to_owned();

    let released = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &format!("/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}/release"),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": claimed_rev,
                "ownership": {
                    "attempt_id": attempt_id,
                    "lease_id": lease_id,
                    "generation": generation
                },
                "reason": "disconnecting"
            }),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let recovery_id = released["recovery"]["recovery_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let task_rev_before = released["task"]["revision"].as_str().unwrap().to_owned();
    let task_state_before = released["task"]["status"].as_str().unwrap().to_owned();
    assert_eq!(task_state_before, "worker_lost");

    // 5. Publish artifacts: verified, DB-unavailable, withdrawn, corrupted-on-disk, missing-on-disk.
    let (good_art, good_ver) = publish_artifact(
        &hub,
        &workspace,
        &project_id,
        &worker_cookie,
        &worker_csrf,
        "good.patch",
        b"diff --git a/a b/a\n+good\n",
    )
    .await;
    let (bad_art, bad_ver) = publish_artifact(
        &hub,
        &workspace,
        &project_id,
        &worker_cookie,
        &worker_csrf,
        "corrupt.patch",
        b"diff --git a/b b/b\n+corrupt\n",
    )
    .await;
    let (withdrawn_art, withdrawn_ver) = publish_artifact(
        &hub,
        &workspace,
        &project_id,
        &worker_cookie,
        &worker_csrf,
        "withdrawn.patch",
        b"diff --git a/c b/c\n+withdrawn\n",
    )
    .await;
    let corrupt_disk_payload = b"diff --git a/d b/d\n+corrupt-on-disk\n";
    let (corrupt_disk_art, corrupt_disk_ver) = publish_artifact(
        &hub,
        &workspace,
        &project_id,
        &worker_cookie,
        &worker_csrf,
        "corrupt-disk.patch",
        corrupt_disk_payload,
    )
    .await;
    let missing_disk_payload = b"diff --git a/e b/e\n+missing-on-disk\n";
    let (missing_disk_art, missing_disk_ver) = publish_artifact(
        &hub,
        &workspace,
        &project_id,
        &worker_cookie,
        &worker_csrf,
        "missing-disk.patch",
        missing_disk_payload,
    )
    .await;

    let salvage_path =
        format!("/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage");

    // 6. Authz & scoping checks on proposeSalvage.
    // Non-former-worker (owner) is denied.
    let owner_propose = post_cookie(
        &hub,
        &owner_cookie,
        &owner_csrf,
        &salvage_path,
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "owner should not propose for worker attempt"
        }),
    )
    .await;
    assert_eq!(owner_propose.status(), StatusCode::FORBIDDEN);

    // Viewer is denied.
    let viewer_propose = post_cookie(
        &hub,
        &viewer_cookie,
        &viewer_csrf,
        &salvage_path,
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "viewer cannot propose"
        }),
    )
    .await;
    assert_eq!(viewer_propose.status(), StatusCode::FORBIDDEN);

    // Mismatched path vs body recovery_id -> 422 invalid_reference.
    let mismatch_err = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": Uuid::new_v4().to_string(),
                "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
                "reason": "mismatched recovery id"
            }),
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(mismatch_err["error"]["code"], "invalid_reference");

    // Wrong recovery_id / wrong task_id / wrong workspace_id -> 404 not_found.
    let wrong_recovery = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{}/salvage",
            Uuid::new_v4()
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "wrong recovery"
        }),
    )
    .await;
    assert_eq!(wrong_recovery.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let nonexistent_recovery_id = Uuid::new_v4().to_string();
    let nonexistent_recovery = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{nonexistent_recovery_id}/salvage"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": nonexistent_recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "nonexistent recovery"
        }),
    )
    .await;
    assert_eq!(nonexistent_recovery.status(), StatusCode::NOT_FOUND);

    // Wrong workspace_id -> 404 not_found on proposeSalvage.
    let wrong_ws_propose = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!(
            "/v1/workspaces/{}/tasks/{task_id}/recovery/{recovery_id}/salvage",
            Uuid::new_v4()
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "wrong workspace"
        }),
    )
    .await;
    assert_eq!(wrong_ws_propose.status(), StatusCode::NOT_FOUND);

    // Wrong task_id (nonexistent and mismatched visible task) -> 404 not_found on proposeSalvage.
    let wrong_task_propose = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{}/recovery/{recovery_id}/salvage",
            Uuid::new_v4()
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "wrong task"
        }),
    )
    .await;
    assert_eq!(wrong_task_propose.status(), StatusCode::NOT_FOUND);

    let other_task_id = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/tasks"),
            &Uuid::new_v4().to_string(),
            json!({
                "project_id": project_id,
                "title": "Other visible task",
                "description": "Task that does not own recovery_id"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mismatched_task_propose = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!("/v1/workspaces/{workspace}/tasks/{other_task_id}/recovery/{recovery_id}/salvage"),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "mismatched task"
        }),
    )
    .await;
    assert_eq!(mismatched_task_propose.status(), StatusCode::NOT_FOUND);

    // Hidden restricted project task -> 404 not_found for worker.
    let secret_task_id = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/tasks"),
            &Uuid::new_v4().to_string(),
            json!({
                "project_id": restricted_project,
                "title": "Hidden task",
                "description": "Not visible to worker"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let hidden_propose = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{secret_task_id}/recovery/{recovery_id}/salvage"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "recovery_id": recovery_id,
            "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
            "reason": "hidden task probe"
        }),
    )
    .await;
    assert_eq!(hidden_propose.status(), StatusCode::NOT_FOUND);

    // 7. Former worker proposes salvage with reported Git metadata + idempotency replay & conflict.
    let propose_key = Uuid::new_v4().to_string();
    let propose_body = json!({
        "recovery_id": recovery_id,
        "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
        "reason": "Recovered local patch",
        "git": {
            "repository_id": repo_id,
            "branch": "wip/salvage",
            "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "dirty_paths": ["src/lib.rs"]
        }
    });
    let proposed_resp = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &salvage_path,
        &propose_key,
        propose_body.clone(),
    )
    .await;
    assert_eq!(proposed_resp.status(), StatusCode::CREATED);
    assert!(proposed_resp.headers().get("idempotent-replay").is_none());
    let proposed: Value = proposed_resp.json().await.unwrap();
    let good_salvage_id = proposed["salvage_id"].as_str().unwrap().to_owned();
    assert_eq!(proposed["recovery_id"], recovery_id);
    assert_eq!(proposed["revision"], "1");
    assert_eq!(proposed["status"], "proposed");

    // Idempotent replay returns exact same 201 with Idempotent-Replay: true.
    let replay_resp = post_cookie(
        &hub,
        &worker_cookie,
        &worker_csrf,
        &salvage_path,
        &propose_key,
        propose_body,
    )
    .await;
    assert_eq!(replay_resp.status(), StatusCode::CREATED);
    assert_eq!(
        replay_resp
            .headers()
            .get("idempotent-replay")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let replayed: Value = replay_resp.json().await.unwrap();
    assert_eq!(replayed, proposed);

    // Same key with different payload -> 409 idempotency_conflict.
    let conflict_resp = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &propose_key,
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
                "reason": "Different reason"
            }),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(conflict_resp["error"]["code"], "idempotency_conflict");

    // Verify reported Git stays `reported` and canonical task state/revision did NOT change.
    let git_status: String = sqlx::query_scalar(
        "SELECT g.verification_status
         FROM aw.salvage_proposals s
         JOIN aw.git_links g ON g.workspace_id = s.workspace_id AND g.git_link_id = s.git_link_id
         WHERE s.salvage_id = $1",
    )
    .bind(Uuid::parse_str(&good_salvage_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(git_status, "reported");

    let task_after_propose = json_at(
        hub.client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(task_after_propose["revision"], task_rev_before);
    assert_eq!(task_after_propose["status"], "worker_lost");

    // 8. Propose two more salvages: one for corrupted/unavailable blob, one for withdrawn version,
    //    and one to reject.
    let bad_salvage_id = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": { "artifact_id": bad_art, "artifact_version_id": bad_ver },
                "reason": "Suspect artifact"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["salvage_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let withdrawn_salvage_id = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": {
                    "artifact_id": withdrawn_art,
                    "artifact_version_id": withdrawn_ver
                },
                "reason": "Soon-to-be-withdrawn artifact"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["salvage_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let reject_salvage_id = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
                "reason": "Duplicate candidate to reject"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["salvage_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let corrupt_disk_salvage_id = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": {
                    "artifact_id": corrupt_disk_art,
                    "artifact_version_id": corrupt_disk_ver
                },
                "reason": "Blob will be corrupted on disk"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["salvage_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let missing_disk_salvage_id = json_at(
        post_cookie(
            &hub,
            &worker_cookie,
            &worker_csrf,
            &salvage_path,
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": recovery_id,
                "patch_or_snapshot": {
                    "artifact_id": missing_disk_art,
                    "artifact_version_id": missing_disk_ver
                },
                "reason": "Blob will be deleted on disk"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["salvage_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Corrupt one blob on disk and delete another on disk while DB metadata remains 'available'.
    let corrupt_disk_sha = sha256_hex(corrupt_disk_payload);
    let corrupt_disk_path = root.0.join(format!(
        "blobs/{workspace}/sha256/{}/{corrupt_disk_sha}",
        &corrupt_disk_sha[..2]
    ));
    fs::write(&corrupt_disk_path, b"corrupted-on-disk-bytes").unwrap();

    let missing_disk_sha = sha256_hex(missing_disk_payload);
    let missing_disk_path = root.0.join(format!(
        "blobs/{workspace}/sha256/{}/{missing_disk_sha}",
        &missing_disk_sha[..2]
    ));
    fs::remove_file(&missing_disk_path).unwrap();

    // Mark bad artifact blob as unavailable in DB, and withdraw withdrawn_ver.
    sqlx::query(
        "UPDATE aw.artifact_blobs b
         SET state = 'unavailable'
         FROM aw.artifact_versions v
         WHERE v.artifact_version_id = $1 AND b.workspace_id = v.workspace_id AND b.sha256 = v.sha256",
    )
    .bind(Uuid::parse_str(&bad_ver).unwrap())
    .execute(&admin)
    .await
    .unwrap();

    sqlx::query(
        "UPDATE aw.artifact_versions SET withdrawn_at = now() WHERE artifact_version_id = $1",
    )
    .bind(Uuid::parse_str(&withdrawn_ver).unwrap())
    .execute(&admin)
    .await
    .unwrap();

    // 9. Register an agent: verify former-worker agent CAN proposeSalvage with recovery.salvage
    //    bearer scope, and verify agent bearer CANNOT call decideSalvage.
    let agent = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/agents"),
            &Uuid::new_v4().to_string(),
            json!({ "display_name": "salvage-bot" }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    let cred = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!("/v1/workspaces/{workspace}/credentials"),
            &Uuid::new_v4().to_string(),
            json!({
                "principal_id": agent_id,
                "authority": {
                    "scopes": [
                        "recovery.reconcile",
                        "recovery.salvage",
                        "artifacts.read",
                        "tasks.read",
                        "tasks.claim",
                        "tasks.handoff"
                    ]
                },
                "expires_at": credential_expiry()
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let agent_token = cred["token"].as_str().unwrap().to_owned();

    // Agent claims other_task_id, releases its lease, and proposes salvage as former worker.
    let agent_claimed = json_at(
        post_bearer(
            &hub,
            &agent_token,
            &format!("/v1/workspaces/{workspace}/tasks/{other_task_id}/claim"),
            &Uuid::new_v4().to_string(),
            json!({ "expected_revision": "1" }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let agent_attempt_id = agent_claimed["ownership"]["attempt_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent_lease_id = agent_claimed["ownership"]["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent_generation = agent_claimed["ownership"]["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent_claimed_rev = agent_claimed["task"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent_released = json_at(
        post_bearer(
            &hub,
            &agent_token,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{other_task_id}/leases/{agent_lease_id}/release"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": agent_claimed_rev,
                "ownership": {
                    "attempt_id": agent_attempt_id,
                    "lease_id": agent_lease_id,
                    "generation": agent_generation
                },
                "reason": "agent disconnecting"
            }),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let agent_recovery_id = agent_released["recovery"]["recovery_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let agent_proposed = json_at(
        post_bearer(
            &hub,
            &agent_token,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{other_task_id}/recovery/{agent_recovery_id}/salvage"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "recovery_id": agent_recovery_id,
                "patch_or_snapshot": { "artifact_id": good_art, "artifact_version_id": good_ver },
                "reason": "Agent former-worker salvage proposal"
            }),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(agent_proposed["status"], "proposed");
    assert_eq!(agent_proposed["revision"], "1");

    let agent_decide = post_bearer(
        &hub,
        &agent_token,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "agent must be denied"
        }),
    )
    .await;
    assert_eq!(agent_decide.status(), StatusCode::FORBIDDEN);

    // 9b. Wrong workspace_id / wrong task_id / wrong recovery_id / restricted project -> 404 on decideSalvage.
    let wrong_ws_decide = post_cookie(
        &hub,
        &owner_cookie,
        &owner_csrf,
        &format!(
            "/v1/workspaces/{}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide",
            Uuid::new_v4()
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "wrong workspace"
        }),
    )
    .await;
    assert_eq!(wrong_ws_decide.status(), StatusCode::NOT_FOUND);

    let wrong_task_decide = post_cookie(
        &hub,
        &owner_cookie,
        &owner_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{other_task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "wrong task"
        }),
    )
    .await;
    assert_eq!(wrong_task_decide.status(), StatusCode::NOT_FOUND);

    let wrong_recovery_decide = post_cookie(
        &hub,
        &owner_cookie,
        &owner_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{agent_recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "wrong recovery"
        }),
    )
    .await;
    assert_eq!(wrong_recovery_decide.status(), StatusCode::NOT_FOUND);

    let hidden_decide = post_cookie(
        &hub,
        &admin_cookie,
        &admin_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{secret_task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "restricted project probe"
        }),
    )
    .await;
    assert_eq!(hidden_decide.status(), StatusCode::NOT_FOUND);

    // 10b. Corrupted-on-disk blob and missing-on-disk blob fail with 422 integrity_mismatch and stay quarantined.
    let corrupt_disk_err = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{corrupt_disk_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "attempt accept corrupted on-disk blob"
            }),
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(corrupt_disk_err["error"]["code"], "integrity_mismatch");
    let corrupt_disk_state: String =
        sqlx::query_scalar("SELECT state FROM aw.salvage_proposals WHERE salvage_id = $1")
            .bind(Uuid::parse_str(&corrupt_disk_salvage_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(corrupt_disk_state, "proposed");

    let missing_disk_err = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{missing_disk_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "attempt accept missing on-disk blob"
            }),
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(missing_disk_err["error"]["code"], "integrity_mismatch");
    let missing_disk_state: String =
        sqlx::query_scalar("SELECT state FROM aw.salvage_proposals WHERE salvage_id = $1")
            .bind(Uuid::parse_str(&missing_disk_salvage_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(missing_disk_state, "proposed");

    // 10c. When artifact_root is None, decideSalvage accept fails closed (503) and keeps proposal quarantined.
    let hub_no_root = Hub::launch(runtime_url.as_str(), None).await;
    let no_root_decide = post_cookie(
        &hub_no_root,
        &owner_cookie,
        &owner_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &Uuid::new_v4().to_string(),
        json!({
            "expected_revision": "1",
            "expected_recovery_revision": "1",
            "decision": "accepted",
            "reason": "must fail closed without artifact root"
        }),
    )
    .await;
    assert_eq!(no_root_decide.status(), StatusCode::SERVICE_UNAVAILABLE);
    drop(hub_no_root);
    let good_state_after_no_root: String =
        sqlx::query_scalar("SELECT state FROM aw.salvage_proposals WHERE salvage_id = $1")
            .bind(Uuid::parse_str(&good_salvage_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(good_state_after_no_root, "proposed");
    let salvage_components_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.recovery_components
         WHERE recovery_package_id = $1 AND component_kind = 'salvage_candidate'",
    )
    .bind(Uuid::parse_str(&recovery_id).unwrap())
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(salvage_components_before, 0);

    // 10. Accepting suspect/unavailable evidence fails with 422 integrity_mismatch and stays quarantined.
    let suspect_err = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{bad_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "attempt accept unverified"
            }),
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(suspect_err["error"]["code"], "integrity_mismatch");
    let bad_state: String =
        sqlx::query_scalar("SELECT state FROM aw.salvage_proposals WHERE salvage_id = $1")
            .bind(Uuid::parse_str(&bad_salvage_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(bad_state, "proposed");

    // 11. Accepting withdrawn artifact fails with 422 invalid_reference and stays quarantined.
    let withdrawn_err = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{withdrawn_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "attempt accept withdrawn"
            }),
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(withdrawn_err["error"]["code"], "invalid_reference");
    let withdrawn_state: String =
        sqlx::query_scalar("SELECT state FROM aw.salvage_proposals WHERE salvage_id = $1")
            .bind(Uuid::parse_str(&withdrawn_salvage_id).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(withdrawn_state, "proposed");

    // 12. Rejecting a proposal works, bumps salvage revision, keeps recovery & canonical state unchanged.
    let rejected = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{reject_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "rejected",
                "reason": "Duplicate proposal"
            }),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["revision"], "2");

    // Re-deciding an already rejected proposal fails with 409 invalid_transition.
    let second_decide = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{reject_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "2",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "Cannot flip rejected"
            }),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(second_decide["error"]["code"], "invalid_transition");

    // 13. Stale revision checks -> 409 revision_conflict.
    let stale_rev = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "99",
                "expected_recovery_revision": "1",
                "decision": "accepted",
                "reason": "stale salvage rev"
            }),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale_rev["error"]["code"], "revision_conflict");

    // 14. Accepting verified evidence succeeds, attaches verified recovery component, and does NOT
    //     mutate canonical task state/revision.
    let accept_key = Uuid::new_v4().to_string();
    let accept_body = json!({
        "expected_revision": "1",
        "expected_recovery_revision": "1",
        "decision": "accepted",
        "reason": "Integrity verified"
    });
    let accepted = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
            ),
            &accept_key,
            accept_body.clone(),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(accepted["revision"], "2");

    // Idempotent replay of decideSalvage.
    let accept_replay = post_cookie(
        &hub,
        &owner_cookie,
        &owner_csrf,
        &format!(
            "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{good_salvage_id}/decide"
        ),
        &accept_key,
        accept_body,
    )
    .await;
    assert_eq!(accept_replay.status(), StatusCode::OK);
    assert_eq!(
        accept_replay
            .headers()
            .get("idempotent-replay")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );

    // Recovery package revision bumped to 2 and includes verified salvage_candidate component.
    let recovery_after = json_at(
        hub.client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(recovery_after["revision"], "2");
    let has_verified_salvage = recovery_after["components"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "salvage_candidate" && c["status"] == "verified");
    assert!(has_verified_salvage, "{recovery_after}");

    // Stale expected_recovery_revision ("1") on another proposal now fails with revision_conflict.
    let stale_recovery = json_at(
        post_cookie(
            &hub,
            &owner_cookie,
            &owner_csrf,
            &format!(
                "/v1/workspaces/{workspace}/tasks/{task_id}/recovery/{recovery_id}/salvage/{bad_salvage_id}/decide"
            ),
            &Uuid::new_v4().to_string(),
            json!({
                "expected_revision": "1",
                "expected_recovery_revision": "1",
                "decision": "rejected",
                "reason": "stale recovery revision"
            }),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(stale_recovery["error"]["code"], "revision_conflict");

    // Task state, revision, checkpoint, and result remain untouched by salvage acceptance.
    let task_after_accept = json_at(
        hub.client
            .get(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(task_after_accept["revision"], task_rev_before);
    assert_eq!(task_after_accept["status"], "worker_lost");
}
