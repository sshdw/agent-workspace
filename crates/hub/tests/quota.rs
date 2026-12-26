//! Quota integration. Ignored unless the disposable foundation database is configured.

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
use sqlx::postgres::PgPoolOptions;
use tokio::time::timeout;
use uuid::Uuid;

const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ORIGIN: &str = "https://hub.example.test";
const PASSWORD: &str = "fixture passphrase exact";
const BOOTSTRAP_SECRET: &str = "bootstrap-secret-fixture-value-ok";
const CSRF_KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const FIXTURE: &str = "aw.fixture.quota.nonproduction";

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

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn expiry() -> String {
    stamp_from_unix(now_unix() + 7 * 86_400)
}

#[tokio::test]
#[ignore = "requires AW_FOUNDATION_ADMIN_DATABASE_URL; product CI includes this test"]
async fn quota_windows_dedup_freshness_budgets_and_claim_gate() {
    let fixture = env::var(ADMIN_DSN).expect("provide the dedicated disposable test database URL");
    let url = reqwest::Url::parse(&fixture).unwrap();
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
    assert_eq!(url.path(), "/aw_foundation_test");
    let mut maintenance_url = url.clone();
    maintenance_url.set_path("/postgres");
    let maintenance = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect(maintenance_url.as_str())
        .await
        .unwrap();
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = 'aw_foundation_test' AND pid <> pg_backend_pid()",
    )
    .execute(&maintenance)
    .await
    .unwrap();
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
    sqlx::raw_sql(
        "DO $$ BEGIN
            CREATE ROLE aw_foundation_migration LOGIN PASSWORD 'foundation-migration-fixture';
        EXCEPTION WHEN duplicate_object THEN NULL; END $$;
        DO $$ BEGIN
            CREATE ROLE aw_foundation_runtime LOGIN PASSWORD 'foundation-runtime-fixture';
        EXCEPTION WHEN duplicate_object THEN NULL; END $$;
        GRANT CREATE ON DATABASE aw_foundation_test TO aw_foundation_migration;
        GRANT CREATE ON SCHEMA public TO aw_foundation_migration;",
    )
    .execute(&admin)
    .await
    .unwrap();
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
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA aw TO aw_foundation_runtime;
         GRANT SELECT ON public._sqlx_migrations TO aw_foundation_runtime;
         GRANT USAGE ON TYPE aw.sha256, aw.object_json, aw.positive_revision, aw.nonnegative_counter, aw.nonnegative_amount
            TO aw_foundation_runtime;
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA aw TO aw_foundation_runtime;",
    )
    .execute(&admin)
    .await
    .unwrap();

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
            "workspace_name": "Quota"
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

    let mutate = |path: String, body: Value| {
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
            json_at(response, StatusCode::CREATED).await
        }
    };
    let project = mutate(
        format!("/v1/workspaces/{workspace}/projects"),
        json!({ "name": "Quota", "review_policy": {} }),
    )
    .await;
    let project_id = project["project_id"].as_str().unwrap();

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
                    "quota.read", "quota.report"
                ] },
                "expires_at": expiry()
            }))
            .send()
            .await
            .unwrap();
        let token = json_at(issued, StatusCode::CREATED).await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let opened = hub.client.post(format!("{}/v1/workspaces/{workspace}/agents/{agent_id}/sessions", hub.base))
            .header("X-AW-Version", "1.0").header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "negotiation": {
                    "client_kind": "cli",
                    "client_version": "0.1.0",
                    "versions": ["1.0"],
                    "capabilities": ["quota.read", "quota.report", "quota.manage", "provider.quota.live"]
                }
            }))
            .send().await.unwrap();
        let session = json_at(opened, StatusCode::CREATED).await["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        (agent_id, token, session)
    }
    let (agent_a, token_a, session_a) = agent(&hub, &cookie, &csrf, &workspace, "A").await;
    let (agent_b, token_b, session_b) = agent(&hub, &cookie, &csrf, &workspace, "B").await;
    // D8 A (BLK-18): restricted projects require direct active grants for both
    // the agent and its owner.
    for agent_id in [&agent_a, &agent_b] {
        mutate(
            format!("/v1/workspaces/{workspace}/projects/{project_id}/grants"),
            json!({
                "principal_id": agent_id,
                "authority": { "scopes": ["tasks.read", "tasks.claim"] },
                "reason": "Authorize quota fixture agent on restricted Quota project"
            }),
        )
        .await;
    }

    let negotiated = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/negotiate", hub.base))
        .header("X-AW-Version", "1.0")
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token_a}"))
        .json(&json!({
            "client_kind": "cli",
            "client_version": "0.1.0",
            "versions": ["1.0"],
            "capabilities": ["quota.read", "quota.report", "quota.manage", "provider.quota.live"]
        }))
        .send()
        .await
        .unwrap();
    let negotiated = json_at(negotiated, StatusCode::OK).await;
    assert_eq!(
        negotiated["capabilities"]["quota.read"]["status"],
        "available"
    );
    assert_eq!(negotiated["capabilities"]["quota.read"]["permitted"], true);
    assert_eq!(
        negotiated["capabilities"]["quota.report"]["status"],
        "available"
    );
    assert_eq!(
        negotiated["capabilities"]["quota.manage"]["status"],
        "available"
    );
    assert_eq!(
        negotiated["capabilities"]["quota.manage"]["permitted"],
        false
    );
    assert_eq!(
        negotiated["capabilities"]["provider.quota.live"]["status"],
        "unknown"
    );
    assert!(
        negotiated["capabilities"]["provider.quota.live"]["reason"]
            .as_str()
            .unwrap()
            .contains("OQ-007")
    );

    let now = now_unix();
    let fresh = stamp_from_unix(now);
    // The pool and both reports must share a fixed window that has not reset yet.
    let weekly_reset = stamp_from_unix(now + 7 * 86_400);
    let pool = |name: &str, kind: &str, semantics: &str, duration: i64, reset: Option<&str>| {
        json!({
            "name": name,
            "provider": "fixture",
            "safe_provider_reference": format!("pool-{name}"),
            "metric": "tokens",
            "unit": "tokens",
            "visibility": "workspace_detail",
            "window": {
                "kind": kind,
                "semantics": semantics,
                "duration_seconds": duration,
                "reset_at": reset,
            }
        })
    };
    let shared = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("shared", "five_hour", "rolling", 18_000, None),
    )
    .await;
    let weekly = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("weekly", "weekly", "fixed", 604_800, Some(&weekly_reset)),
    )
    .await;
    let unknown = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("unknown", "five_hour", "rolling", 18_000, None),
    )
    .await;
    let stale = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("stale", "five_hour", "rolling", 18_000, None),
    )
    .await;
    let limited = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("limited", "five_hour", "rolling", 18_000, None),
    )
    .await;
    let exhausted = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("exhausted", "five_hour", "rolling", 18_000, None),
    )
    .await;
    let budget_pool = mutate(
        format!("/v1/workspaces/{workspace}/quota/pools"),
        pool("budget", "daily", "rolling", 86_400, None),
    )
    .await;
    assert_eq!(shared["window"]["kind"], "five_hour");
    assert_eq!(weekly["window"]["kind"], "weekly");
    assert_eq!(weekly["window"]["reset_at"], weekly_reset);
    let shared_id = shared["pool_id"].as_str().unwrap();
    let weekly_id = weekly["pool_id"].as_str().unwrap();

    let members = |pool_id: &str, agents: Vec<&str>, revision: &str| {
        let cookie = cookie.clone();
        let csrf = csrf.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        let workspace = workspace.clone();
        let pool_id = pool_id.to_owned();
        let body = json!({
            "expected_revision": revision,
            "agent_ids": agents,
            "reason": "Link the consented workers.",
        });
        async move {
            let response = client
                .put(format!(
                    "{base}/v1/workspaces/{workspace}/quota/pools/{pool_id}/members"
                ))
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
            json_at(response, StatusCode::OK).await
        }
    };
    members(
        shared_id,
        vec![agent_a.as_str(), agent_b.as_str()],
        shared["revision"].as_str().unwrap(),
    )
    .await;
    members(
        weekly_id,
        vec![agent_a.as_str()],
        weekly["revision"].as_str().unwrap(),
    )
    .await;
    members(
        unknown["pool_id"].as_str().unwrap(),
        vec![agent_a.as_str()],
        unknown["revision"].as_str().unwrap(),
    )
    .await;
    members(
        stale["pool_id"].as_str().unwrap(),
        vec![agent_a.as_str()],
        stale["revision"].as_str().unwrap(),
    )
    .await;
    members(
        limited["pool_id"].as_str().unwrap(),
        vec![agent_a.as_str()],
        limited["revision"].as_str().unwrap(),
    )
    .await;
    members(
        exhausted["pool_id"].as_str().unwrap(),
        vec![agent_a.as_str()],
        exhausted["revision"].as_str().unwrap(),
    )
    .await;
    members(
        budget_pool["pool_id"].as_str().unwrap(),
        vec![agent_b.as_str()],
        budget_pool["revision"].as_str().unwrap(),
    )
    .await;

    let observe = |pool_id: &str, body: Value| {
        let cookie = cookie.clone();
        let csrf = csrf.clone();
        let base = hub.base.clone();
        let client = hub.client.clone();
        let workspace = workspace.clone();
        let pool_id = pool_id.to_owned();
        async move {
            client
                .post(format!(
                    "{base}/v1/workspaces/{workspace}/quota/pools/{pool_id}/observations"
                ))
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
    };
    let observation = |pool_id: &str,
                       source: &str,
                       source_id: &str,
                       observed: &str,
                       remaining: Option<&str>,
                       limit: Option<&str>,
                       availability: &str,
                       rate_limited: bool,
                       utilization: Option<&str>,
                       attributable: Option<&str>,
                       kind: &str,
                       semantics: &str,
                       duration: i64,
                       reset: Option<&str>,
                       source_kind: &str| {
        let mut body = json!({
            "pool_id": pool_id,
            "metric": "tokens",
            "unit": "tokens",
            "window": {"kind": kind, "semantics": semantics, "duration_seconds": duration, "reset_at": reset},
            "observed_at": observed,
            "source_kind": source_kind,
            "source_ref": source,
            "confidence": "reported",
            "used": null,
            "limit": limit,
            "remaining": remaining,
            "utilization": utilization,
            "availability": availability,
            "rate_limited": rate_limited,
            "source_observation_id": source_id,
        });
        if let Some(increment) = attributable {
            body["attributable_increment"] = json!(increment);
        }
        body
    };

    let first = json_at(
        observe(
            shared_id,
            observation(
                shared_id,
                FIXTURE,
                "shared-1",
                &fresh,
                Some("40"),
                Some("100"),
                "available",
                false,
                Some("60"),
                Some("1"),
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let duplicate = json_at(
        observe(
            shared_id,
            observation(
                shared_id,
                FIXTURE,
                "shared-1",
                &fresh,
                Some("40"),
                Some("100"),
                "available",
                false,
                Some("60"),
                Some("1"),
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(duplicate["observation_id"], first["observation_id"]);
    assert_eq!(first["confidence"], "verified");
    let conflict = json_at(
        observe(
            shared_id,
            observation(
                shared_id,
                FIXTURE,
                "shared-1",
                &fresh,
                Some("1"),
                Some("100"),
                "available",
                false,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(conflict["error"]["code"], "revision_conflict");
    let late_stamp = "2026-11-01T00:00:00.000000Z";
    json_at(
        observe(
            shared_id,
            observation(
                shared_id,
                FIXTURE,
                "shared-late",
                late_stamp,
                Some("0"),
                Some("100"),
                "exhausted",
                false,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let dashboard = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/quota/pools/{shared_id}",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let dashboard = json_at(dashboard, StatusCode::OK).await;
    assert_eq!(dashboard["latest_observation"]["remaining"], "40");
    assert_eq!(dashboard["availability"], "available");

    let weekly_obs = observation(
        weekly_id,
        FIXTURE,
        "week-1",
        &fresh,
        Some("10"),
        Some("100"),
        "near_limit",
        false,
        Some("80"),
        None,
        "weekly",
        "fixed",
        604_800,
        Some(&weekly_reset),
        "documented_output",
    );
    mutate(
        format!("/v1/workspaces/{workspace}/quota/alert-rules"),
        json!({
            "pool_id": weekly_id,
            "threshold": "50",
            "metric": "tokens",
            "enabled": true,
        }),
    )
    .await;
    let weekly_first = json_at(
        observe(weekly_id, weekly_obs.clone()).await,
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(weekly_first["confidence"], "verified");
    assert_eq!(weekly_first["freshness"], "fresh");
    assert_eq!(weekly_first["window"]["reset_at"], weekly_reset);
    assert!(weekly_first["observation_id"].is_string());
    let weekly_retry = json_at(observe(weekly_id, weekly_obs).await, StatusCode::CREATED).await;
    assert_eq!(
        weekly_retry["observation_id"],
        weekly_first["observation_id"]
    );

    json_at(
        observe(
            unknown["pool_id"].as_str().unwrap(),
            observation(
                unknown["pool_id"].as_str().unwrap(),
                "unbound-source",
                "unk-1",
                &fresh,
                Some("0"),
                Some("10"),
                "exhausted",
                false,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    json_at(
        observe(
            stale["pool_id"].as_str().unwrap(),
            observation(
                stale["pool_id"].as_str().unwrap(),
                FIXTURE,
                "stale-1",
                "2020-01-01T00:00:00.000000Z",
                Some("0"),
                Some("10"),
                "exhausted",
                false,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    json_at(
        observe(
            limited["pool_id"].as_str().unwrap(),
            observation(
                limited["pool_id"].as_str().unwrap(),
                FIXTURE,
                "rate-1",
                &fresh,
                None,
                None,
                "exhausted",
                true,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "supported_adapter",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let stale_view = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/quota/pools/{}",
            hub.base,
            stale["pool_id"].as_str().unwrap()
        ))
        .header("X-AW-Version", "1.0")
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    let stale_view = json_at(stale_view, StatusCode::OK).await;
    assert_eq!(stale_view["freshness"], "stale");
    assert_eq!(stale_view["availability"], "unknown");

    mutate(format!("/v1/workspaces/{workspace}/quota/budgets"), json!({
        "name": "Shared tokens",
        "metric": "tokens",
        "unit": "tokens",
        "limit": "100",
        "pool_id": shared_id,
        "window": {"kind": "five_hour", "semantics": "rolling", "duration_seconds": 18_000, "reset_at": null}
    })).await;
    mutate(format!("/v1/workspaces/{workspace}/quota/budgets"), json!({
        "name": "Isolated requests",
        "metric": "requests",
        "unit": "requests",
        "limit": "1",
        "pool_id": budget_pool["pool_id"],
        "window": {"kind": "daily", "semantics": "rolling", "duration_seconds": 86_400, "reset_at": null}
    })).await;
    mutate(format!("/v1/workspaces/{workspace}/quota/budgets"), json!({
        "name": "Hard tokens",
        "metric": "tokens",
        "unit": "tokens",
        "limit": "1",
        "pool_id": budget_pool["pool_id"],
        "window": {"kind": "daily", "semantics": "rolling", "duration_seconds": 86_400, "reset_at": null}
    })).await;
    json_at(
        observe(
            budget_pool["pool_id"].as_str().unwrap(),
            observation(
                budget_pool["pool_id"].as_str().unwrap(),
                FIXTURE,
                "budget-1",
                &fresh,
                None,
                None,
                "available",
                false,
                None,
                Some("2"),
                "daily",
                "rolling",
                86_400,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;

    let shared_uuid = Uuid::parse_str(shared_id).unwrap();
    let observations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.usage_observations WHERE pool_id = $1")
            .bind(shared_uuid)
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(observations, 2);
    let contributions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.budget_usage_contributions WHERE source_pool_id = $1",
    )
    .bind(shared_uuid)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!(contributions, 1);
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM aw.quota_alerts WHERE pool_id = $1")
        .bind(Uuid::parse_str(weekly_id).unwrap())
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(alerts, 1);
    let isolated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.budget_usage_contributions c
         JOIN aw.workspace_budget_revisions r
           ON r.workspace_id = c.workspace_id AND r.budget_id = c.budget_id AND r.revision = c.budget_revision
         WHERE c.source_pool_id = $1 AND r.unit = 'requests'",
    )
    .bind(Uuid::parse_str(budget_pool["pool_id"].as_str().unwrap()).unwrap())
    .fetch_one(&admin).await.unwrap();
    assert_eq!(isolated, 0);

    async fn task(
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
                "description": "Quota eligibility.",
                "priority": 0,
                "acceptance_criteria": ["recorded"]
            }))
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::CREATED).await["task_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn claim(hub: &Hub, workspace: &str, task_id: &str, token: &str, session: &str) -> Value {
        let response = hub
            .client
            .post(format!(
                "{}/v1/workspaces/{workspace}/tasks/{task_id}/claim",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "expected_revision": "1", "session_id": session }))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&body).unwrap_or(json!({ "raw": body }));
        json!({ "status": status.as_u16(), "body": value })
    }

    let unknown_task = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        project_id,
        "Unknown source",
    )
    .await;
    let unknown_claim = claim(&hub, &workspace, &unknown_task, &token_a, &session_a).await;
    assert_eq!(unknown_claim["status"], 200, "{unknown_claim}");
    let stale_task = task(&hub, &cookie, &csrf, &workspace, project_id, "Stale sample").await;
    let stale_claim = claim(&hub, &workspace, &stale_task, &token_a, &session_a).await;
    assert_eq!(stale_claim["status"], 200, "{stale_claim}");
    let rate_task = task(&hub, &cookie, &csrf, &workspace, project_id, "Rate limited").await;
    let rate_claim = claim(&hub, &workspace, &rate_task, &token_a, &session_a).await;
    assert_eq!(rate_claim["status"], 200, "{rate_claim}");

    json_at(
        observe(
            exhausted["pool_id"].as_str().unwrap(),
            observation(
                exhausted["pool_id"].as_str().unwrap(),
                FIXTURE,
                "gone-1",
                &fresh,
                Some("0"),
                Some("10"),
                "available",
                false,
                None,
                None,
                "five_hour",
                "rolling",
                18_000,
                None,
                "official_api",
            ),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let blocked_task = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        project_id,
        "Fresh exhaustion",
    )
    .await;
    let blocked = claim(&hub, &workspace, &blocked_task, &token_a, &session_a).await;
    assert_eq!(blocked["status"], 409, "{blocked}");
    assert_eq!(blocked["body"]["error"]["code"], "quota_blocked");
    assert!(
        blocked["body"]["error"]["details"]["reason"]
            .as_str()
            .unwrap()
            .contains("no eligible replacement")
    );
    let leases: i64 = sqlx::query_scalar("SELECT count(*) FROM aw.task_leases WHERE task_id = $1")
        .bind(Uuid::parse_str(&blocked_task).unwrap())
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(leases, 0);
    let blockers: i64 =
        sqlx::query_scalar("SELECT count(*) FROM aw.task_blockers WHERE task_id = $1")
            .bind(Uuid::parse_str(&blocked_task).unwrap())
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(blockers, 1);

    let budget_task = task(
        &hub,
        &cookie,
        &csrf,
        &workspace,
        project_id,
        "Budget isolation",
    )
    .await;
    let budget_claim = claim(&hub, &workspace, &budget_task, &token_b, &session_b).await;
    assert_eq!(budget_claim["status"], 409, "{budget_claim}");
    assert_eq!(budget_claim["body"]["error"]["code"], "quota_blocked");
    assert!(
        budget_claim["body"]["error"]["details"]["reason"]
            .as_str()
            .unwrap()
            .contains("budget")
    );
}
