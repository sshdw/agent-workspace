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
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use tokio::time::timeout;
use uuid::Uuid;

const RUNTIME_DSN: &str = "AW_HUB_DATABASE_URL";
const MIGRATION_DSN: &str = "AW_HUB_MIGRATION_DATABASE_URL";
const LISTEN_ADDR: &str = "AW_HUB_LISTEN_ADDR";
const ADMIN_DSN: &str = "AW_FOUNDATION_ADMIN_DATABASE_URL";
const IDENTITY_ADMIN_DSN: &str = "AW_IDENTITY_ADMIN_DATABASE_URL";
const ORIGIN: &str = "https://hub.example.test";
const INCARNATION: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

/// Credential expiry inside the 30-day ceiling. A year-2099 timestamp is `invalid_request`.
fn credential_expiry() -> String {
    const DAY: u64 = 86_400;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_secs();
    let target = now + 7 * DAY;
    let (year, month, day) = civil_from_unix_days(target / DAY);
    let sod = target % DAY;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000000Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

fn civil_from_unix_days(days: u64) -> (i32, u32, u32) {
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
    (year as i32, month as u32, day as u32)
}

#[test]
fn civil_dates_match_known_unix_days() {
    assert_eq!(civil_from_unix_days(0), (1970, 1, 1));
    assert_eq!(civil_from_unix_days(20_788), (2026, 12, 1));
    let expiry = credential_expiry();
    assert_eq!(expiry.len(), "2026-12-08T00:00:00.000000Z".len());
    assert!(expiry.ends_with(".000000Z"));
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
    async fn launch(database: &str, setup_secret: &str) -> Self {
        let mut child = RunningChild::start(
            command(&["serve"])
                .env(RUNTIME_DSN, database)
                .env(LISTEN_ADDR, "127.0.0.1:0")
                .env(
                    "AW_HUB_BOOTSTRAP_SECRET_DIGEST",
                    bootstrap_digest(setup_secret),
                )
                .env("AW_HUB_TRUSTED_ORIGIN", ORIGIN)
                .env("AW_HUB_CSRF_HMAC_KEY", random_secret())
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

    fn patch(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .patch(format!("{}{path}", self.base))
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

fn public_error(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            let error = value.get("error")?;
            Some(format!(
                "code={} message={}",
                error.get("code").and_then(Value::as_str).unwrap_or(""),
                error.get("message").and_then(Value::as_str).unwrap_or("")
            ))
        })
        .unwrap_or_else(|| "non-envelope body omitted".to_owned())
}

async fn json_ok(response: Response, status: StatusCode) -> Value {
    let actual = response.status();
    let url = response.url().clone();
    let cache = response
        .headers()
        .get("cache-control")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let version = response
        .headers()
        .get("x-aw-version")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(actual, status, "{url} {}", public_error(&body));
    assert_eq!(cache, "no-store");
    assert_eq!(version, "1.0");
    serde_json::from_str(&body).unwrap()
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

async fn admin_stmt(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

struct Person {
    cookie: String,
    csrf: String,
    principal: String,
}

/// Who may issue and revoke project grants: a workspace owner, or an admin
/// holding a live `projects.manage` grant on that exact project.
struct GrantCheck<'a> {
    hub: &'a Hub,
    admin: &'a PgPool,
    runtime_role: &'a str,
    workspace: &'a str,
    owner: Person,
    steward: Person,
    peer: Person,
    reader: Person,
    expires: &'a str,
}

const MANAGE: &[&str] = &["projects.read", "projects.manage"];
const READ: &[&str] = &["projects.read"];

impl GrantCheck<'_> {
    fn signed(&self, who: &Person, path: &str, body: Value) -> reqwest::RequestBuilder {
        self.hub
            .post(&format!("/v1/workspaces/{}{path}", self.workspace))
            .header("Origin", ORIGIN)
            .header("Cookie", &who.cookie)
            .header("X-AW-CSRF", &who.csrf)
            .json(&body)
    }

    fn token(&self, token: &str, path: &str, body: Value) -> reqwest::RequestBuilder {
        self.hub
            .post(&format!("/v1/workspaces/{}{path}", self.workspace))
            .bearer_auth(token)
            .json(&body)
    }

    fn grant(
        &self,
        who: &Person,
        project: &str,
        principal: &str,
        scopes: &[&str],
    ) -> reqwest::RequestBuilder {
        self.signed(
            who,
            &format!("/projects/{project}/grants"),
            json!({ "principal_id": principal, "authority": { "scopes": scopes }, "reason": "access" }),
        )
    }

    fn revoke(&self, who: &Person, project: &str, grant: &str) -> reqwest::RequestBuilder {
        self.signed(
            who,
            &format!("/projects/{project}/grants/{grant}/revoke"),
            json!({ "expected_revision": "1", "reason": "access" }),
        )
    }

    async fn granted(&self, request: reqwest::RequestBuilder) -> String {
        json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["project_grant_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn revoked(&self, request: reqwest::RequestBuilder) {
        let body = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
        assert_eq!(body["status"], "revoked");
    }

    async fn project(&self, who: &Person, visibility: &str) -> String {
        let request = self.signed(
            who,
            "/projects",
            json!({ "name": "Grants", "review_policy": {}, "visibility": visibility }),
        );
        json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["project_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn bearer(&self, who: &Person, principal: &str, scope: &str) -> Value {
        let request = self.signed(
            who,
            "/credentials",
            json!({ "principal_id": principal, "authority": { "scopes": [scope] }, "expires_at": self.expires }),
        );
        json_ok(request.send().await.unwrap(), StatusCode::CREATED).await
    }

    /// Everything a refused grant write must leave alone.
    async fn state(&self) -> (i64, i64, i64, i64) {
        sqlx::query_as(
            "SELECT count(*), count(revoked_at), sum(revision)::bigint,
                    (SELECT authz_epoch FROM aw.workspace_clocks WHERE workspace_id = $1::uuid)
             FROM aw.project_grants",
        )
        .bind(self.workspace)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn sql(&self, sql: &'static str, id: &str) {
        let done = sqlx::query(sql).bind(id).execute(self.admin).await.unwrap();
        assert_eq!(done.rows_affected(), 1);
    }

    /// Send every request, and report the ones that were not refused as expected
    /// or that changed a grant. Refusals must carry one indistinguishable body.
    async fn refuse(
        &self,
        status: StatusCode,
        code: &str,
        requests: Vec<(&str, reqwest::RequestBuilder)>,
    ) {
        let before = self.state().await;
        let mut wrong = Vec::new();
        let mut bodies = std::collections::BTreeSet::new();
        for (label, request) in requests {
            let response = request.send().await.unwrap();
            let actual = response.status();
            let mut body = response.json::<Value>().await.unwrap();
            if actual != status || body["error"]["code"] != code {
                wrong.push(format!("{label}: {actual} {body}"));
            } else {
                body["error"]["request_id"] = Value::Null;
                bodies.insert(body.to_string());
            }
        }
        assert!(wrong.is_empty(), "not refused: {wrong:#?}");
        assert_eq!(bodies.len(), 1, "distinguishable refusals: {bodies:#?}");
        assert_eq!(self.state().await, before);
    }

    async fn conceal(&self, requests: Vec<(&str, reqwest::RequestBuilder)>) {
        self.refuse(StatusCode::NOT_FOUND, "not_found", requests)
            .await;
    }

    /// Run `change` under the workspace clock while `request` waits for it.
    async fn race(
        &self,
        request: reqwest::RequestBuilder,
        change: Option<(&'static str, &str)>,
    ) -> Response {
        self.race_account(request, change, None).await
    }

    /// `race` that first locks the account of the principal `account`. A write holds
    /// its browser session before it waits for the clock, so a change of the session
    /// or the account can only come first by holding the account.
    async fn race_account(
        &self,
        request: reqwest::RequestBuilder,
        change: Option<(&'static str, &str)>,
        account: Option<&str>,
    ) -> Response {
        let mut managing = self.admin.begin().await.unwrap();
        if let Some(principal) = account {
            sqlx::query(
                "SELECT 1 FROM aw.human_users WHERE user_id = (SELECT user_id
                    FROM aw.principals WHERE principal_id = $1::uuid) FOR UPDATE",
            )
            .bind(principal)
            .execute(&mut *managing)
            .await
            .unwrap();
        }
        sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1::uuid FOR UPDATE")
            .bind(self.workspace)
            .execute(&mut *managing)
            .await
            .unwrap();
        let racing = tokio::spawn(request.send());
        timeout(Duration::from_secs(20), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                    WHERE usename = $1 AND wait_event_type = 'Lock')",
            )
            .bind(self.runtime_role)
            .fetch_one(self.admin)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the write waits for the held locks");
        if let Some((sql, id)) = change {
            let done = sqlx::query(sql)
                .bind(id)
                .execute(&mut *managing)
                .await
                .unwrap();
            assert_eq!(done.rows_affected(), 1);
        }
        managing.commit().await.unwrap();
        racing.await.unwrap().unwrap()
    }

    async fn run(&self) {
        let (owner, steward, peer, reader) = (&self.owner, &self.steward, &self.peer, &self.reader);
        let unknown = Uuid::new_v4().to_string();
        let project = self.project(owner, "restricted").await;
        let open = self.project(owner, "workspace").await;
        let other = self.project(owner, "restricted").await;
        let readers = self
            .granted(self.grant(owner, &project, &reader.principal, READ))
            .await;

        // The workspace role alone manages no project. The refusal does not tell a
        // project or grant that exists from one that does not.
        let undesignated = || {
            vec![
                (
                    "self grant",
                    self.grant(steward, &project, &steward.principal, MANAGE),
                ),
                (
                    "self grant, workspace-visible project",
                    self.grant(steward, &open, &steward.principal, READ),
                ),
                (
                    "grant to a member",
                    self.grant(steward, &project, &reader.principal, READ),
                ),
                (
                    "revoke another's grant",
                    self.revoke(steward, &project, &readers),
                ),
                (
                    "unknown project",
                    self.grant(steward, &unknown, &steward.principal, READ),
                ),
                ("unknown grant", self.revoke(steward, &project, &unknown)),
                (
                    "grant of an unknown project",
                    self.revoke(steward, &unknown, &readers),
                ),
                (
                    "wrong revision",
                    self.signed(
                        steward,
                        &format!("/projects/{project}/grants/{readers}/revoke"),
                        json!({ "expected_revision": "7", "reason": "access" }),
                    ),
                ),
            ]
        };
        self.conceal(undesignated()).await;

        // Neither a grant without `projects.manage` nor one on another project helps.
        self.granted(self.grant(owner, &project, &steward.principal, READ))
            .await;
        self.granted(self.grant(owner, &other, &steward.principal, MANAGE))
            .await;
        self.conceal(undesignated()).await;

        // Designated by the owner, the admin manages this project until the
        // designation is revoked, expires, or stops being a direct grant.
        let designation = self
            .granted(self.grant(owner, &project, &steward.principal, MANAGE))
            .await;
        let works = async || {
            let issued = self
                .granted(self.grant(steward, &project, &reader.principal, &["tasks.read"]))
                .await;
            self.revoked(self.revoke(steward, &project, &issued)).await;
        };
        works().await;
        self.conceal(vec![
            (
                "grant of another project",
                self.revoke(steward, &other, &readers),
            ),
            ("unknown grant", self.revoke(steward, &project, &unknown)),
        ])
        .await;
        for (lose, restore) in [
            (
                "UPDATE aw.project_grants SET created_at = clock_timestamp() - interval '2 hours',
                    expires_at = clock_timestamp() - interval '1 hour' WHERE grant_id = $1::uuid",
                "UPDATE aw.project_grants SET expires_at = NULL WHERE grant_id = $1::uuid",
            ),
            (
                "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
                 WHERE grant_id = $1::uuid",
                "UPDATE aw.project_grants SET revoked_at = NULL WHERE grant_id = $1::uuid",
            ),
            (
                "UPDATE aw.project_grants g SET parent_grant_id = (SELECT p.grant_id
                    FROM aw.project_grants p WHERE p.project_id = g.project_id
                      AND p.grant_id <> g.grant_id LIMIT 1) WHERE grant_id = $1::uuid",
                "UPDATE aw.project_grants SET parent_grant_id = NULL WHERE grant_id = $1::uuid",
            ),
            (
                "UPDATE aw.project_grants SET permission_scope = permission_scope ||
                    '{\"task_ids\":[]}' WHERE grant_id = $1::uuid",
                "UPDATE aw.project_grants SET permission_scope =
                    jsonb_build_object('scopes', permission_scope->'scopes')
                 WHERE grant_id = $1::uuid",
            ),
        ] {
            self.sql(lose, &designation).await;
            self.conceal(undesignated()).await;
            self.sql(restore, &designation).await;
            works().await;
        }

        // Without the admin role the designation is worth nothing.
        const DEMOTE: &str =
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid";
        const PROMOTE: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        self.sql(DEMOTE, &steward.principal).await;
        self.refuse(StatusCode::FORBIDDEN, "permission_denied", undesignated())
            .await;
        self.sql(PROMOTE, &steward.principal).await;

        // A designated admin cannot designate, and leaves the grants of owners and
        // admins, their own included, to an owner.
        let owners = self
            .granted(self.grant(owner, &project, &owner.principal, READ))
            .await;
        let peers = self
            .granted(self.grant(owner, &project, &peer.principal, READ))
            .await;
        let managing_reader = self
            .granted(self.grant(owner, &project, &reader.principal, MANAGE))
            .await;
        self.refuse(
            StatusCode::FORBIDDEN,
            "permission_denied",
            vec![
                (
                    "designate a member",
                    self.grant(steward, &project, &reader.principal, MANAGE),
                ),
                (
                    "designate an admin",
                    self.grant(steward, &project, &peer.principal, MANAGE),
                ),
                (
                    "renew the own designation",
                    self.grant(steward, &project, &steward.principal, MANAGE),
                ),
                (
                    "extend the own access",
                    self.grant(steward, &project, &steward.principal, READ),
                ),
                (
                    "grant to an owner",
                    self.grant(steward, &project, &owner.principal, READ),
                ),
                (
                    "revoke an owner's grant",
                    self.revoke(steward, &project, &owners),
                ),
                (
                    "revoke an admin's grant",
                    self.revoke(steward, &project, &peers),
                ),
                (
                    "revoke a designation",
                    self.revoke(steward, &project, &managing_reader),
                ),
                (
                    "revoke the own designation",
                    self.revoke(steward, &project, &designation),
                ),
            ],
        )
        .await;

        // What a designated admin issues inherits the designation's expiry when it has
        // one. The API cannot set one, so the fixture does. Losing the designation or
        // the role does not revoke what was already issued.
        self.sql(
            "UPDATE aw.project_grants SET expires_at = clock_timestamp() + interval '1 hour'
             WHERE grant_id = $1::uuid",
            &designation,
        )
        .await;
        let bounded = self
            .granted(self.grant(steward, &project, &reader.principal, READ))
            .await;
        let same_deadline: bool = sqlx::query_scalar(
            "SELECT a.expires_at IS NOT NULL AND a.expires_at = b.expires_at
             FROM aw.project_grants a, aw.project_grants b
             WHERE a.grant_id = $1::uuid AND b.grant_id = $2::uuid",
        )
        .bind(&bounded)
        .bind(&designation)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(same_deadline);
        self.sql(
            "UPDATE aw.project_grants SET expires_at = NULL WHERE grant_id = $1::uuid",
            &designation,
        )
        .await;

        // A token adds its ceiling to the same rule, and no agent manages grants.
        let grant_path = format!("/projects/{project}/grants");
        let body = json!({ "principal_id": reader.principal, "authority": { "scopes": READ } });
        let manager = self
            .bearer(steward, &steward.principal, "projects.manage")
            .await;
        let manager_token = manager["token"].as_str().unwrap();
        let by_token = self
            .granted(self.token(manager_token, &grant_path, body.clone()))
            .await;
        self.revoked(self.revoke(steward, &project, &by_token))
            .await;
        self.conceal(vec![(
            "token without a designation",
            self.token(
                manager_token,
                &format!("/projects/{open}/grants"),
                body.clone(),
            ),
        )])
        .await;
        let narrow = self
            .bearer(steward, &steward.principal, "projects.read")
            .await;
        let agent = json_ok(
            self.signed(owner, "/agents", json!({ "display_name": "Grants" }))
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let agent = agent["agent_id"].as_str().unwrap();
        self.granted(self.grant(owner, &project, agent, MANAGE))
            .await;
        let agent = self.bearer(owner, agent, "projects.manage").await;
        self.refuse(
            StatusCode::FORBIDDEN,
            "permission_denied",
            vec![
                (
                    "token without the scope",
                    self.token(narrow["token"].as_str().unwrap(), &grant_path, body.clone()),
                ),
                (
                    "agent",
                    self.token(agent["token"].as_str().unwrap(), &grant_path, body.clone()),
                ),
            ],
        )
        .await;

        // A live token of a disabled account writes no grants.
        let owning = self
            .bearer(owner, &owner.principal, "projects.manage")
            .await;
        let owner_token = owning["token"].as_str().unwrap();
        for (person, token) in [(owner, owner_token), (steward, manager_token)] {
            let issued = self
                .granted(self.token(token, &grant_path, body.clone()))
                .await;
            let revoke = || {
                self.token(
                    token,
                    &format!("{grant_path}/{issued}/revoke"),
                    json!({ "expected_revision": "1", "reason": "access" }),
                )
            };
            self.sql(
                "UPDATE aw.human_users SET disabled_at = clock_timestamp() WHERE user_id =
                    (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)",
                &person.principal,
            )
            .await;
            self.refuse(
                StatusCode::UNAUTHORIZED,
                "invalid_credential",
                vec![
                    (
                        "grant by a disabled account",
                        self.token(token, &grant_path, body.clone()),
                    ),
                    ("revoke by a disabled account", revoke()),
                ],
            )
            .await;
            self.sql(
                "UPDATE aw.human_users SET disabled_at = NULL WHERE user_id =
                    (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)",
                &person.principal,
            )
            .await;
            self.revoked(revoke()).await;
        }

        // Creating a project designates its creator. An owner needs no grant on it.
        let created = self.project(peer, "restricted").await;
        let issued = self
            .granted(self.grant(peer, &created, &reader.principal, READ))
            .await;
        self.revoked(self.revoke(owner, &created, &issued)).await;
        self.granted(self.grant(owner, &created, &owner.principal, READ))
            .await;
        let creators: String = sqlx::query_scalar(
            "SELECT grant_id::text FROM aw.project_grants
             WHERE project_id = $1::uuid AND principal_id = $2::uuid",
        )
        .bind(&created)
        .bind(&peer.principal)
        .fetch_one(self.admin)
        .await
        .unwrap();
        self.revoked(self.revoke(owner, &created, &creators)).await;
        self.conceal(vec![(
            "creator without the designation",
            self.grant(peer, &created, &reader.principal, READ),
        )])
        .await;

        // A write that waited for the workspace clock decides on what was committed
        // meanwhile, including a deadline that passed.
        let write = || self.grant(steward, &project, &reader.principal, READ);
        json_ok(self.race(write(), None).await, StatusCode::CREATED).await;
        let before = self.state().await;
        json_error(
            self.race(write(), Some((DEMOTE, &steward.principal))).await,
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        self.sql(PROMOTE, &steward.principal).await;
        json_error(
            self.race(
                self.token(manager_token, &grant_path, body.clone()),
                Some((
                    "UPDATE aw.api_tokens SET revoked_at = clock_timestamp()
                     WHERE api_token_id = $1::uuid",
                    manager["credential"]["credential_id"].as_str().unwrap(),
                )),
            )
            .await,
            StatusCode::UNAUTHORIZED,
            "invalid_credential",
        )
        .await;
        let expired = Some((
            "WITH ended AS (
                UPDATE aw.project_grants SET expires_at = clock_timestamp() + interval '50 milliseconds'
                WHERE grant_id = $1::uuid RETURNING 1
             ) SELECT pg_sleep(0.2) FROM ended",
            designation.as_str(),
        ));
        for request in [write(), self.revoke(steward, &project, &readers)] {
            json_error(
                self.race(request, expired).await,
                StatusCode::NOT_FOUND,
                "not_found",
            )
            .await;
            self.sql(
                "UPDATE aw.project_grants SET expires_at = NULL WHERE grant_id = $1::uuid",
                &designation,
            )
            .await;
        }
        for request in [write(), self.revoke(steward, &project, &readers)] {
            json_error(
                self.race(
                    request,
                    Some((
                        "UPDATE aw.project_grants SET revoked_at = clock_timestamp()
                         WHERE grant_id = $1::uuid",
                        &designation,
                    )),
                )
                .await,
                StatusCode::NOT_FOUND,
                "not_found",
            )
            .await;
            self.sql(
                "UPDATE aw.project_grants SET revoked_at = NULL WHERE grant_id = $1::uuid",
                &designation,
            )
            .await;
        }
        assert_eq!(self.state().await, before);
        works().await;
    }

    fn group(&self, who: &Person, key: Uuid, body: &Value) -> reqwest::RequestBuilder {
        self.signed(who, "/groups", body.clone())
            .header("Idempotency-Key", key.to_string())
    }

    /// Who may create a group, whom it may name, and what a retry returns.
    async fn groups(&self) {
        const OWNER: &str =
            "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";
        const ADMIN: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        const REMOVE: &str = "UPDATE aw.memberships SET removed_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const REJOIN: &str =
            "UPDATE aw.memberships SET removed_at = NULL WHERE principal_id = $1::uuid";
        const DISABLE: &str = "UPDATE aw.principals SET disabled_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const ENABLE: &str =
            "UPDATE aw.principals SET disabled_at = NULL WHERE principal_id = $1::uuid";
        const REVOKE: &str = "UPDATE aw.api_tokens SET revoked_at = clock_timestamp()
            WHERE api_token_id = $1::uuid";
        const LOCK_OUT: &str = "UPDATE aw.human_users SET disabled_at = clock_timestamp()
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const LET_IN: &str = "UPDATE aw.human_users SET disabled_at = NULL
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const STOP: &str = "UPDATE aw.agents SET lifecycle = 'stopped' WHERE agent_id = $1::uuid";
        const START: &str = "UPDATE aw.agents SET lifecycle = 'active' WHERE agent_id = $1::uuid";
        const EXPIRE: &str = "UPDATE aw.agents
            SET lifetime_ends_at = created_at + interval '1 microsecond' WHERE agent_id = $1::uuid";
        const ENDLESS: &str =
            "UPDATE aw.agents SET lifetime_ends_at = NULL WHERE agent_id = $1::uuid";

        let (owner, steward, peer, reader) = (&self.owner, &self.steward, &self.peer, &self.reader);
        let workspace = Uuid::parse_str(self.workspace).unwrap();
        let new = Uuid::new_v4;
        // Every table a group is written to.
        let written = || async {
            sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64)>(
                "SELECT (SELECT count(*) FROM aw.workspace_groups),
                        (SELECT count(*) FROM aw.workspace_group_members),
                        (SELECT count(*) FROM aw.workspace_objects WHERE object_type = 'group'),
                        (SELECT count(*) FROM aw.operations WHERE operation_kind = 'createGroup'),
                        (SELECT count(*) FROM aw.audit_records WHERE target_type = 'group'),
                        (SELECT count(*) FROM aw.outbox_events WHERE aggregate_type = 'group')",
            )
            .fetch_one(self.admin)
            .await
            .unwrap()
        };
        // Refusals of one kind share one body.
        let refuse = async |status: StatusCode,
                            code: &str,
                            requests: Vec<(&str, reqwest::RequestBuilder)>| {
            let mut bodies = std::collections::BTreeSet::new();
            for (label, request) in requests {
                let response = request.send().await.unwrap();
                let actual = response.status();
                let mut body = response.json::<Value>().await.unwrap();
                assert_eq!(actual, status, "{label}: {body}");
                assert_eq!(body["error"]["code"], code, "{label}");
                body["error"]["request_id"] = Value::Null;
                bodies.insert(body.to_string());
            }
            assert_eq!(bodies.len(), 1, "distinguishable refusals: {bodies:#?}");
        };

        // The members come back as a sorted set. The list shows the group without them.
        let mut sorted = [&owner.principal, &steward.principal, &reader.principal];
        sorted.sort();
        let [first, second, third] = sorted;
        for (name, asked, stored) in [
            (
                "readers",
                Some(json!([third, first, second])),
                json!(sorted),
            ),
            ("empty", Some(json!([])), json!([])),
            ("absent", None, json!([])),
        ] {
            let mut body = json!({ "name": name });
            if let Some(asked) = asked {
                body["member_principal_ids"] = asked;
            }
            let response = self.group(owner, new(), &body).send().await.unwrap();
            assert!(response.headers().get("idempotent-replay").is_none());
            let group = json_ok(response, StatusCode::CREATED).await;
            let id = group["group_id"].as_str().unwrap();
            assert_eq!(
                group,
                json!({ "group_id": id, "name": name, "revision": "1",
                    "member_principal_ids": stored })
            );
            let listed = self
                .hub
                .get(&format!(
                    "/v1/workspaces/{}/groups?limit=200",
                    self.workspace
                ))
                .header("Cookie", &reader.cookie);
            let listed = json_ok(listed.send().await.unwrap(), StatusCode::OK).await;
            assert!(
                listed["items"]
                    .as_array()
                    .unwrap()
                    .contains(&json!({ "group_id": id, "name": name, "revision": "1" }))
            );
            let recorded: (Value, i64, i64, i64) = sqlx::query_as(
                "SELECT
                   (SELECT COALESCE(jsonb_agg(principal_id ORDER BY principal_id), '[]')
                    FROM aw.workspace_group_members WHERE workspace_id = $1 AND group_id = $2),
                   (SELECT count(*) FROM aw.outbox_events
                    WHERE workspace_id = $1 AND aggregate_type = 'group' AND aggregate_id = $2
                      AND event_type = 'group.changed' AND aggregate_version = 1
                      AND payload = '{\"change\": \"created\"}'::jsonb AND project_id IS NULL
                      AND actor_principal_id = $3::uuid),
                   (SELECT count(*) FROM aw.audit_records
                    WHERE workspace_id = $1 AND target_type = 'group' AND target_id = $2
                      AND action = 'members.manage' AND result = 'succeeded'
                      AND project_id IS NULL AND actor_principal_id = $3::uuid),
                   (SELECT count(*) FROM aw.workspace_objects
                    WHERE workspace_id = $1 AND object_type = 'group' AND object_id = $2
                      AND project_id IS NULL AND archived_at IS NULL)",
            )
            .bind(workspace)
            .bind(Uuid::parse_str(id).unwrap())
            .bind(&owner.principal)
            .fetch_one(self.admin)
            .await
            .unwrap();
            assert_eq!(recorded, (stored, 1, 1, 1));
        }

        // A retry names the same set in any order. The key is bound to the rest.
        let key = new();
        let wanted = json!({ "name": "retry", "member_principal_ids": [first, second] });
        self.sql(OWNER, &steward.principal).await;
        let made = self.group(steward, key, &wanted).send().await.unwrap();
        let made = json_ok(made, StatusCode::CREATED).await;
        let before = written().await;
        let turned = json!({ "name": "retry", "member_principal_ids": [second, first] });
        let replayed = async || {
            for body in [&wanted, &turned] {
                let again = self.group(steward, key, body).send().await.unwrap();
                assert_eq!(again.headers()["idempotent-replay"], "true");
                assert_eq!(json_ok(again, StatusCode::CREATED).await, made);
            }
        };
        replayed().await;
        refuse(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            vec![
                (
                    "other name",
                    self.group(
                        steward,
                        key,
                        &json!({ "name": "other", "member_principal_ids": [first, second] }),
                    ),
                ),
                (
                    "other members",
                    self.group(
                        steward,
                        key,
                        &json!({ "name": "retry", "member_principal_ids": [first] }),
                    ),
                ),
            ],
        )
        .await;

        // Only an owner manages members, on a retry as well. A token adds its ceiling,
        // and no agent or service qualifies.
        let scope = "members.manage";
        let manager = self.bearer(steward, &steward.principal, scope).await;
        let narrow = self
            .bearer(steward, &steward.principal, "workspace.read")
            .await;
        let agent_id = self.agent(steward, None).await;
        let agent = self.bearer(steward, &agent_id, scope).await;
        let service = self.bearer(steward, &steward.principal, scope).await;
        let id = |issued: &Value| {
            issued["credential"]["credential_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        sqlx::query(
            "WITH made AS (
                INSERT INTO aw.principals (workspace_id, principal_id, kind, created_at)
                VALUES ($1, $2, 'service', clock_timestamp())
             ) SELECT 1",
        )
        .bind(workspace)
        .bind(key)
        .execute(self.admin)
        .await
        .unwrap();
        sqlx::query("UPDATE aw.api_tokens SET principal_id = $2 WHERE api_token_id = $1::uuid")
            .bind(id(&service))
            .bind(key)
            .execute(self.admin)
            .await
            .unwrap();
        let by_token = |issued: &Value, key: Uuid| {
            self.token(issued["token"].as_str().unwrap(), "/groups", wanted.clone())
                .header("Idempotency-Key", key.to_string())
        };
        // The key belongs to the principal, so its token replays the browser's request.
        let again = by_token(&manager, key).send().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, StatusCode::CREATED).await, made);
        assert_eq!(written().await, before);
        json_ok(
            by_token(&manager, new()).send().await.unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let before = written().await;
        let forbidden = StatusCode::FORBIDDEN;
        refuse(
            forbidden,
            "permission_denied",
            vec![
                ("token without the scope", by_token(&narrow, new())),
                ("retry without the scope", by_token(&narrow, key)),
                ("agent of an owner", by_token(&agent, new())),
                ("service", by_token(&service, new())),
                ("admin", self.group(peer, new(), &wanted)),
                ("member", self.group(reader, new(), &wanted)),
            ],
        )
        .await;
        self.sql(ADMIN, &steward.principal).await;
        refuse(
            forbidden,
            "permission_denied",
            vec![
                ("retry by a former owner", self.group(steward, key, &wanted)),
                ("retry by their token", by_token(&manager, key)),
            ],
        )
        .await;
        self.sql(OWNER, &steward.principal).await;
        self.sql(REMOVE, &steward.principal).await;
        refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            vec![(
                "retry by a removed owner",
                self.group(steward, key, &wanted),
            )],
        )
        .await;
        self.sql(REJOIN, &steward.principal).await;
        replayed().await;

        // The token is bound to its workspace. An unknown workspace reads the same.
        let foreign: (String, String) = sqlx::query_as(
            "SELECT p.workspace_id::text, p.principal_id::text FROM aw.principals p
             WHERE p.workspace_id <> $1 AND p.user_id =
                (SELECT user_id FROM aw.principals WHERE principal_id = $2::uuid) LIMIT 1",
        )
        .bind(workspace)
        .bind(&owner.principal)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let elsewhere = |workspace: &str| {
            self.hub
                .post(&format!("/v1/workspaces/{workspace}/groups"))
                .bearer_auth(manager["token"].as_str().unwrap())
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "name": "elsewhere" }))
        };
        refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            vec![
                ("another workspace", elsewhere(&foreign.0)),
                ("unknown workspace", elsewhere(&new().to_string())),
            ],
        )
        .await;

        // Every kind of principal can be a member. An agent takes a caller who can read
        // it: its own owner, with the read scope when a token asks.
        assert_eq!(written().await, before);
        let naming_as = |who: &Person, members: Value| {
            self.group(
                who,
                new(),
                &json!({ "name": "named", "member_principal_ids": members }),
            )
        };
        let naming = |members: Value| naming_as(owner, members);
        let service = key.to_string();
        let accepted = async |who: &Person, member: &str| {
            let response = naming_as(who, json!([member])).send().await.unwrap();
            let group = json_ok(response, StatusCode::CREATED).await;
            assert_eq!(group["member_principal_ids"], json!([member]));
        };
        accepted(steward, &agent_id).await;
        accepted(owner, &service).await;
        let mut mixed = [first, &agent_id, &service];
        mixed.sort();
        let group = naming_as(steward, json!(mixed)).send().await.unwrap();
        let group = json_ok(group, StatusCode::CREATED).await;
        assert_eq!(group["member_principal_ids"], json!(mixed));
        let child = self.agent(steward, Some(&agent_id)).await;
        let readers = self.agent(reader, None).await;
        let before = written().await;

        // Everyone else is refused the same way.
        let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
        let unknown = new().to_string();
        let strangers: Vec<String> = (0..100).map(|_| new().to_string()).collect();
        let reference = "invalid_reference";
        refuse(
            unprocessable,
            reference,
            vec![
                ("unknown", naming(json!([unknown]))),
                ("one unknown", naming(json!([first, unknown, second]))),
                ("another workspace", naming(json!([foreign.1]))),
                ("another owner's agent", naming(json!([agent_id]))),
                ("child agent", naming_as(steward, json!([child]))),
                (
                    "agent by a token that cannot read it",
                    self.token(
                        manager["token"].as_str().unwrap(),
                        "/groups",
                        json!({ "name": "named", "member_principal_ids": [agent_id] }),
                    )
                    .header("Idempotency-Key", new().to_string()),
                ),
                ("most members", naming(json!(strangers))),
            ],
        )
        .await;
        for (label, who, member, lose, restore, id) in [
            (
                "removed member",
                owner,
                &peer.principal,
                REMOVE,
                REJOIN,
                &peer.principal,
            ),
            (
                "disabled member",
                owner,
                &peer.principal,
                DISABLE,
                ENABLE,
                &peer.principal,
            ),
            (
                "disabled account",
                owner,
                &peer.principal,
                LOCK_OUT,
                LET_IN,
                &peer.principal,
            ),
            (
                "disabled service",
                owner,
                &service,
                DISABLE,
                ENABLE,
                &service,
            ),
            (
                "disabled agent",
                steward,
                &agent_id,
                DISABLE,
                ENABLE,
                &agent_id,
            ),
            ("stopped agent", steward, &agent_id, STOP, START, &agent_id),
            (
                "expired agent",
                steward,
                &agent_id,
                EXPIRE,
                ENDLESS,
                &agent_id,
            ),
            (
                "agent of a removed owner",
                steward,
                &readers,
                REMOVE,
                REJOIN,
                &reader.principal,
            ),
        ] {
            self.sql(lose, id).await;
            refuse(
                unprocessable,
                reference,
                vec![
                    ("unknown", naming(json!([unknown]))),
                    (label, naming_as(who, json!([member]))),
                    (label, naming_as(who, json!([owner.principal, member]))),
                ],
            )
            .await;
            self.sql(restore, id).await;
        }
        // What was refused for its state alone is accepted once that is restored.
        assert_eq!(written().await, before);
        accepted(owner, &peer.principal).await;
        accepted(owner, &service).await;
        accepted(steward, &agent_id).await;
        let before = written().await;

        // A write that waited for the workspace clock decides on what was committed
        // meanwhile.
        let member = json!([peer.principal]);
        let raced = self
            .race(naming(member.clone()), Some((REMOVE, &peer.principal)))
            .await;
        json_error(raced, unprocessable, reference).await;
        self.sql(REJOIN, &peer.principal).await;
        let raced = self
            .race(
                naming_as(steward, json!([agent_id])),
                Some((STOP, &agent_id)),
            )
            .await;
        json_error(raced, unprocessable, reference).await;
        self.sql(START, &agent_id).await;
        let raced = self
            .race(
                self.group(steward, new(), &wanted),
                Some((ADMIN, &steward.principal)),
            )
            .await;
        json_error(raced, forbidden, "permission_denied").await;
        self.sql(OWNER, &steward.principal).await;
        let raced = self
            .race(by_token(&manager, new()), Some((REVOKE, &id(&manager))))
            .await;
        json_error(raced, StatusCode::UNAUTHORIZED, "invalid_credential").await;

        let raw = |body: String| self.group(owner, new(), &Value::Null).body(body);
        for bad in [
            String::new(),
            "{".to_owned(),
            "null".to_owned(),
            r#"["bad"]"#.to_owned(),
            r#"{"name":"bad","name":"bad"}"#.to_owned(),
            json!({}).to_string(),
            json!({ "name": "" }).to_string(),
            json!({ "name": 1 }).to_string(),
            json!({ "name": null }).to_string(),
            json!({ "name": "x".repeat(201) }).to_string(),
            json!({ "name": "b\u{0}d" }).to_string(),
            json!({ "name": "bad", "revision": "1" }).to_string(),
            json!({ "name": "bad", "member_principal_ids": null }).to_string(),
            json!({ "name": "bad", "member_principal_ids": first }).to_string(),
            json!({ "name": "bad", "member_principal_ids": [null] }).to_string(),
            json!({ "name": "bad", "member_principal_ids": ["nope"] }).to_string(),
            json!({ "name": "bad", "member_principal_ids": [first.replace('-', "")] }).to_string(),
            json!({ "name": "bad", "member_principal_ids": [first, first] }).to_string(),
            json!({ "name": "bad", "member_principal_ids":
                (0..101).map(|_| new().to_string()).collect::<Vec<_>>() })
            .to_string(),
        ] {
            let response = raw(bad.clone()).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
            json_error(response, StatusCode::BAD_REQUEST, "invalid_request").await;
        }

        // A browser needs the exact origin and the CSRF proof, and every caller needs
        // a credential, a key and a JSON body.
        let path = format!("/v1/workspaces/{}/groups", self.workspace);
        let bare = || self.hub.post(&path).json(&wanted);
        let keyed = || bare().header("Idempotency-Key", new().to_string());
        let cookie = || keyed().header("Cookie", &owner.cookie);
        for (request, status, code) in [
            (keyed(), StatusCode::UNAUTHORIZED, "authentication_required"),
            (cookie().header("Origin", ORIGIN), forbidden, "csrf_failed"),
            (
                cookie()
                    .header("X-AW-CSRF", &owner.csrf)
                    .header("Origin", "https://elsewhere.example.test"),
                forbidden,
                "origin_rejected",
            ),
            (
                self.signed(owner, "/groups", wanted.clone()),
                StatusCode::PRECONDITION_FAILED,
                "precondition_required",
            ),
            (
                self.signed(owner, "/groups", wanted.clone())
                    .header("Idempotency-Key", key.simple().to_string()),
                StatusCode::BAD_REQUEST,
                "invalid_request",
            ),
        ] {
            json_error(request.send().await.unwrap(), status, code).await;
        }
        assert_eq!(written().await, before);

        // The longest name counts characters, not bytes.
        let longest = json!({ "name": "\u{1f600}".repeat(200) });
        json_ok(
            self.group(owner, new(), &longest).send().await.unwrap(),
            StatusCode::CREATED,
        )
        .await;
        self.sql(ADMIN, &steward.principal).await;
    }

    fn regroup(
        &self,
        who: &Person,
        group: &str,
        key: Uuid,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        self.hub
            .patch(&format!("/v1/workspaces/{}/groups/{group}", self.workspace))
            .header("Origin", ORIGIN)
            .header("Cookie", &who.cookie)
            .header("X-AW-CSRF", &who.csrf)
            .header("Idempotency-Key", key.to_string())
            .json(body)
    }

    fn retire(
        &self,
        who: &Person,
        group: &str,
        key: Uuid,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        self.signed(who, &format!("/groups/{group}/archive"), body.clone())
            .header("Idempotency-Key", key.to_string())
    }

    /// Everything that a group write may change, in one comparable value.
    async fn group_state(&self) -> Value {
        sqlx::query_scalar(
            "SELECT jsonb_build_object(
                'groups', (SELECT jsonb_agg(to_jsonb(g) ORDER BY group_id)
                    FROM aw.workspace_groups g),
                'members', (SELECT jsonb_agg(to_jsonb(m) ORDER BY group_id, principal_id)
                    FROM aw.workspace_group_members m),
                'objects', (SELECT jsonb_agg(to_jsonb(o) ORDER BY object_id)
                    FROM aw.workspace_objects o WHERE object_type = 'group'),
                'operations', (SELECT count(*) FROM aw.operations),
                'audit', (SELECT count(*) FROM aw.audit_records),
                'events', (SELECT count(*) FROM aw.outbox_events),
                'epoch', (SELECT authz_epoch FROM aw.workspace_clocks
                    WHERE workspace_id = $1::uuid))",
        )
        .bind(self.workspace)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    async fn epoch(&self) -> i64 {
        self.state().await.3
    }

    /// Who may edit or archive a group, what that does to the messages sent to it, and
    /// what a retry returns.
    async fn group_lifecycle(&self) {
        const OWNER: &str =
            "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";
        const ADMIN: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        const REMOVE: &str = "UPDATE aw.memberships SET removed_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const REJOIN: &str =
            "UPDATE aw.memberships SET removed_at = NULL WHERE principal_id = $1::uuid";
        const STOP: &str = "UPDATE aw.agents SET lifecycle = 'stopped' WHERE agent_id = $1::uuid";
        const RAISE: &str =
            "UPDATE aw.workspace_groups SET revision = revision + 1 WHERE group_id = $1::uuid";

        let (owner, steward, peer, reader) = (&self.owner, &self.steward, &self.peer, &self.reader);
        let workspace = Uuid::parse_str(self.workspace).unwrap();
        let new = Uuid::new_v4;
        let ok = StatusCode::OK;
        let conflict = StatusCode::CONFLICT;
        let forbidden = StatusCode::FORBIDDEN;
        let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
        let sorted = |ids: &[&str]| {
            let mut ids = ids.to_vec();
            ids.sort_unstable();
            json!(ids)
        };
        let made = async |who: &Person, name: &str, members: &[&str]| {
            let body = json!({ "name": name, "member_principal_ids": members });
            let response = self.group(who, new(), &body).send().await.unwrap();
            let group = json_ok(response, StatusCode::CREATED).await;
            group["group_id"].as_str().unwrap().to_owned()
        };
        let edit = async |who: &Person, group: &str, body: Value| {
            let response = self.regroup(who, group, new(), &body).send().await.unwrap();
            assert!(response.headers().get("idempotent-replay").is_none());
            json_ok(response, ok).await
        };
        let stored = async |group: &str| -> Value {
            sqlx::query_scalar(
                "SELECT COALESCE(jsonb_agg(principal_id ORDER BY principal_id), '[]')
                 FROM aw.workspace_group_members WHERE workspace_id = $1 AND group_id = $2::uuid",
            )
            .bind(workspace)
            .bind(group)
            .fetch_one(self.admin)
            .await
            .unwrap()
        };
        let listed = async |group: &str| -> Option<Value> {
            let url = format!("/v1/workspaces/{}/groups?limit=200", self.workspace);
            let request = self.hub.get(&url).header("Cookie", &reader.cookie);
            let page = json_ok(request.send().await.unwrap(), ok).await;
            let items = page["items"].as_array().unwrap();
            items.iter().find(|item| item["group_id"] == group).cloned()
        };
        // The newest event and audit record of a group: change, version, reason, actor.
        let recorded = async |group: &str| -> Value {
            sqlx::query_scalar(
                "SELECT jsonb_build_array(
                    (SELECT jsonb_build_array(event_type, payload, aggregate_version,
                                              actor_principal_id, project_id)
                     FROM aw.outbox_events WHERE workspace_id = $1 AND aggregate_type = 'group'
                       AND aggregate_id = $2::uuid ORDER BY aggregate_version DESC LIMIT 1),
                    (SELECT jsonb_build_array(action, result, target_version, reason,
                                              actor_principal_id, project_id)
                     FROM aw.audit_records WHERE workspace_id = $1 AND target_type = 'group'
                       AND target_id = $2::uuid ORDER BY target_version DESC LIMIT 1))",
            )
            .bind(workspace)
            .bind(group)
            .fetch_one(self.admin)
            .await
            .unwrap()
        };

        // Two messages to one group and one to another, each with an inbox item. The
        // peer joins later, so no snapshot names them.
        let group = made(owner, "desk", &[&owner.principal, &reader.principal]).await;
        let other = made(owner, "other desk", &[&reader.principal]).await;
        let mut sent = Vec::new();
        for target in [&group, &group, &other] {
            let (message, item) = (new(), new());
            for sql in [
                "INSERT INTO aw.messages (workspace_id, message_id, author_principal_id, audience,
                                          kind, body, created_at)
                 SELECT $1, $2, $5::uuid, 'addressed', 'text', 'hello', clock_timestamp()
                 WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL AND $6::uuid IS NOT NULL",
                "INSERT INTO aw.message_recipient_groups (workspace_id, message_id, group_id)
                 SELECT $1, $2, $3::uuid
                 WHERE $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL",
                "INSERT INTO aw.message_group_recipient_snapshots
                    (workspace_id, message_id, group_id, recipient_principal_id)
                 SELECT $1, $2, $3::uuid, $4::uuid
                 WHERE $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL",
                "INSERT INTO aw.inbox_items (workspace_id, recipient_principal_id, inbox_item_id,
                                             kind, message_id, dedup_key, created_at)
                 SELECT $1, $4::uuid, $6, 'notification', $2, $6::text, clock_timestamp()
                 WHERE $3::uuid IS NOT NULL AND $5::uuid IS NOT NULL",
            ] {
                sqlx::query(sql)
                    .bind(workspace)
                    .bind(message)
                    .bind(target)
                    .bind(&reader.principal)
                    .bind(&owner.principal)
                    .bind(item)
                    .execute(self.admin)
                    .await
                    .unwrap();
            }
            sent.push((message.to_string(), item.to_string()));
        }
        let read = |who: &Person, path: String| {
            let request = self
                .hub
                .get(&format!("/v1/workspaces/{}{path}", self.workspace))
                .header("Cookie", &who.cookie);
            async move { request.send().await.unwrap() }
        };
        // Which of the three messages the reader sees, in the history, alone and in the inbox.
        let sees = async |expected: [bool; 3]| {
            let history = json_ok(read(reader, "/messages?limit=200".to_owned()).await, ok).await;
            let inbox = json_ok(read(reader, "/inbox?limit=200".to_owned()).await, ok).await;
            let has = |page: &Value, key: &str, id: &str| {
                let items = page["items"].as_array().unwrap();
                items.iter().any(|item| item[key] == id)
            };
            for ((message, item), expected) in sent.iter().zip(expected) {
                assert_eq!(has(&history, "message_id", message), expected);
                assert_eq!(has(&inbox, "inbox_item_id", item), expected);
                let single = read(reader, format!("/messages/{message}")).await;
                let status = if expected { ok } else { StatusCode::NOT_FOUND };
                assert_eq!(single.status(), status);
            }
        };
        let cursors = async || {
            let mut out = Vec::new();
            for path in ["/messages", "/inbox"] {
                let page = json_ok(read(reader, format!("{path}?limit=1")).await, ok).await;
                let next = page["next_cursor"].as_str().unwrap();
                out.push(format!("{path}?limit=1&page_cursor={next}"));
            }
            out
        };
        let retired = async |cursors: Vec<String>| {
            for cursor in cursors {
                json_error(read(reader, cursor).await, conflict, "scope_changed").await;
            }
        };
        sees([true; 3]).await;

        // A new name leaves the members, what they see and their cursors alone. The
        // answer does not name members that the caller did not name.
        let (epoch, held) = (self.epoch().await, cursors().await);
        let renamed = edit(
            owner,
            &group,
            json!({ "expected_revision": "1", "name": "front desk" }),
        )
        .await;
        assert_eq!(
            renamed,
            json!({ "group_id": group, "name": "front desk", "revision": "2" })
        );
        let both = sorted(&[&owner.principal, &reader.principal]);
        assert_eq!(stored(&group).await, both);
        assert_eq!(listed(&group).await, Some(renamed));
        assert_eq!(self.epoch().await, epoch);
        for cursor in held {
            json_ok(read(reader, cursor).await, ok).await;
        }
        assert_eq!(
            recorded(&group).await,
            json!([
                ["group.changed", { "change": "updated" }, 2, owner.principal, null],
                ["members.manage", "succeeded", 2, null, owner.principal, null]
            ])
        );
        // The same set again changes nobody's access, and keeps when each one joined.
        let joined = self.group_state().await["members"].clone();
        let same = edit(
            owner,
            &group,
            json!({ "expected_revision": "2",
                "member_principal_ids": [both[1], both[0]] }),
        )
        .await;
        assert_eq!(
            same,
            json!({ "group_id": group, "name": "front desk", "revision": "3",
                "member_principal_ids": both })
        );
        assert_eq!(self.group_state().await["members"], joined);
        assert_eq!(self.epoch().await, epoch);
        // An edit may name nothing to change.
        let nothing = edit(owner, &group, json!({ "expected_revision": "3" })).await;
        assert_eq!(
            nothing,
            json!({ "group_id": group, "name": "front desk", "revision": "4" })
        );
        assert_eq!(stored(&group).await, both);

        // Leaving hides the messages to that group only, and retires open cursors.
        let held = cursors().await;
        let without = edit(
            owner,
            &group,
            json!({ "expected_revision": "4", "name": "desk",
                "member_principal_ids": [peer.principal, owner.principal] }),
        )
        .await;
        let swapped = sorted(&[&owner.principal, &peer.principal]);
        assert_eq!(
            without,
            json!({ "group_id": group, "name": "desk", "revision": "5",
                "member_principal_ids": swapped })
        );
        assert_eq!(stored(&group).await, swapped);
        assert_eq!(self.epoch().await, epoch + 1);
        retired(held).await;
        sees([false, false, true]).await;
        // Joining later does not open what was sent before.
        for (message, _) in &sent[..2] {
            let response = read(peer, format!("/messages/{message}")).await;
            json_error(response, StatusCode::NOT_FOUND, "not_found").await;
        }
        // Coming back does, for whoever the message was sent to.
        let back = json!({ "expected_revision": "5",
            "member_principal_ids": [reader.principal] });
        edit(owner, &group, back).await;
        assert_eq!(self.epoch().await, epoch + 2);
        sees([true; 3]).await;
        let held = cursors().await;
        let emptied = json!({ "expected_revision": "6", "member_principal_ids": [] });
        let emptied = edit(owner, &group, emptied).await;
        assert_eq!(emptied["member_principal_ids"], json!([]));
        assert_eq!(stored(&group).await, json!([]));
        assert_eq!(self.epoch().await, epoch + 3);
        retired(held).await;
        sees([false, false, true]).await;
        let back = json!({ "expected_revision": "7",
            "member_principal_ids": [reader.principal, peer.principal] });
        edit(owner, &group, back).await;
        sees([true; 3]).await;

        // Whoever is added must qualify as for a new group. Whoever stays need not: they
        // stay if named, also an agent the caller cannot read, and leave if not.
        self.sql(OWNER, &steward.principal).await;
        let agent = self.agent(steward, None).await;
        let desk = made(steward, "mixed", &[&agent, &peer.principal]).await;
        let reference = "invalid_reference";
        let naming = |who: &Person, group: &str, revision: &str, members: &[&str]| {
            self.regroup(
                who,
                group,
                new(),
                &json!({ "expected_revision": revision, "member_principal_ids": members }),
            )
        };
        let unknown = new().to_string();
        let before = self.group_state().await;
        self.refuse(
            unprocessable,
            reference,
            vec![
                (
                    "unknown",
                    naming(owner, &group, "8", &[&unknown, &reader.principal]),
                ),
                (
                    "another owner's agent",
                    naming(owner, &group, "8", &[&agent]),
                ),
            ],
        )
        .await;
        assert_eq!(self.group_state().await, before);
        self.sql(REMOVE, &peer.principal).await;
        self.sql(STOP, &agent).await;
        let grown = [&agent, &peer.principal, &reader.principal].map(String::as_str);
        let response = naming(owner, &desk, "1", &grown).send().await.unwrap();
        let kept = json_ok(response, ok).await;
        assert_eq!(kept["member_principal_ids"], sorted(&grown));
        assert_eq!(stored(&desk).await, sorted(&grown));
        json_ok(
            naming(steward, &desk, "2", &[&reader.principal])
                .send()
                .await
                .unwrap(),
            ok,
        )
        .await;
        let before = self.group_state().await;
        self.refuse(
            unprocessable,
            reference,
            vec![
                ("stopped agent", naming(steward, &desk, "3", &[&agent])),
                (
                    "removed member",
                    naming(owner, &desk, "3", &[&peer.principal]),
                ),
            ],
        )
        .await;
        assert_eq!(self.group_state().await, before);
        self.sql(REJOIN, &peer.principal).await;

        // Archiving takes the group from the list, the inbox and the messages. Its
        // members and messages stay on record, and its author keeps the message.
        let (epoch, held) = (self.epoch().await, cursors().await);
        let members = stored(&group).await;
        let key = new();
        let wanted = json!({ "expected_revision": "8", "reason": "desk closed" });
        let response = self.retire(owner, &group, key, &wanted).send().await;
        let archived = json_ok(response.unwrap(), ok).await;
        let at = archived["archived_at"].as_str().unwrap();
        assert_eq!(
            archived,
            json!({ "group_id": group, "name": "desk", "revision": "9", "archived_at": at })
        );
        let marked: (bool, bool, i64) = sqlx::query_as(
            "SELECT g.archived_at = $3::timestamptz, o.archived_at = $3::timestamptz, g.revision
             FROM aw.workspace_groups g JOIN aw.workspace_objects o
               ON o.workspace_id = g.workspace_id AND o.object_id = g.group_id
              AND o.object_type = 'group'
             WHERE g.workspace_id = $1 AND g.group_id = $2::uuid",
        )
        .bind(workspace)
        .bind(&group)
        .bind(at)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(marked, (true, true, 9));
        assert_eq!(
            recorded(&group).await,
            json!([
                ["group.changed", { "change": "updated" }, 9, owner.principal, null],
                ["members.manage", "succeeded", 9, "desk closed", owner.principal, null]
            ])
        );
        assert_eq!(stored(&group).await, members);
        assert_eq!(listed(&group).await, None);
        assert_eq!(self.epoch().await, epoch + 1);
        retired(held).await;
        sees([false, false, true]).await;
        json_ok(read(owner, format!("/messages/{}", sent[0].0)).await, ok).await;

        // An archived group is gone for every write, whatever its revision.
        let foreign: (String, String) = sqlx::query_as(
            "WITH made AS (
                INSERT INTO aw.workspace_groups (workspace_id, group_id, name)
                SELECT workspace_id, $2, 'foreign' FROM aw.workspaces
                WHERE workspace_id <> $1 LIMIT 1 RETURNING workspace_id, group_id
             ) SELECT workspace_id::text, group_id::text FROM made",
        )
        .bind(workspace)
        .bind(new())
        .fetch_one(self.admin)
        .await
        .unwrap();
        let before = self.group_state().await;
        let rename = |revision: &str| json!({ "expected_revision": revision, "name": "late" });
        let close = |revision: &str| json!({ "expected_revision": revision, "reason": "late" });
        self.conceal(vec![
            (
                "edit archived",
                self.regroup(owner, &group, new(), &rename("9")),
            ),
            (
                "edit archived, stale",
                self.regroup(owner, &group, new(), &rename("1")),
            ),
            (
                "archive again",
                self.retire(owner, &group, new(), &close("9")),
            ),
            (
                "edit unknown",
                self.regroup(owner, &unknown, new(), &rename("1")),
            ),
            (
                "archive unknown",
                self.retire(owner, &unknown, new(), &close("1")),
            ),
            (
                "edit foreign",
                self.regroup(owner, &foreign.1, new(), &rename("1")),
            ),
            (
                "archive foreign",
                self.retire(owner, &foreign.1, new(), &close("1")),
            ),
        ])
        .await;

        // A key returns what it did once, and is bound to all it asked for.
        let again = self
            .retire(owner, &group, key, &wanted)
            .send()
            .await
            .unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, ok).await, archived);
        assert_eq!(self.group_state().await, before);
        let key = new();
        let team = made(steward, "team", &[]).await;
        let [low, high] = {
            let mut ids = [&owner.principal, &reader.principal];
            ids.sort_unstable();
            ids
        };
        let wanted = json!({ "expected_revision": "1", "member_principal_ids": [low, high] });
        let turned = json!({ "expected_revision": "1", "member_principal_ids": [high, low] });
        let response = self.regroup(steward, &team, key, &wanted).send().await;
        let first = json_ok(response.unwrap(), ok).await;
        // The replay also survives later edits.
        edit(steward, &team, rename("2")).await;
        let before = self.group_state().await;
        for body in [&wanted, &turned] {
            let again = self
                .regroup(steward, &team, key, body)
                .send()
                .await
                .unwrap();
            assert_eq!(again.headers()["idempotent-replay"], "true");
            assert_eq!(json_ok(again, ok).await, first);
        }
        self.refuse(
            conflict,
            "idempotency_conflict",
            vec![
                ("fewer members", {
                    let body = json!({ "expected_revision": "1", "member_principal_ids": [low] });
                    self.regroup(steward, &team, key, &body)
                }),
                ("no members", {
                    let body = json!({ "expected_revision": "1", "member_principal_ids": [] });
                    self.regroup(steward, &team, key, &body)
                }),
                ("members left out", {
                    let body = json!({ "expected_revision": "1" });
                    self.regroup(steward, &team, key, &body)
                }),
                ("a name", {
                    let mut body = wanted.clone();
                    body["name"] = json!("team");
                    self.regroup(steward, &team, key, &body)
                }),
                ("other revision", {
                    let mut body = wanted.clone();
                    body["expected_revision"] = json!("3");
                    self.regroup(steward, &team, key, &body)
                }),
                ("other group", self.regroup(steward, &other, key, &wanted)),
                (
                    "other action",
                    self.retire(steward, &team, key, &close("3")),
                ),
            ],
        )
        .await;
        self.refuse(
            conflict,
            "revision_conflict",
            vec![
                (
                    "stale edit",
                    self.regroup(steward, &team, new(), &rename("2")),
                ),
                (
                    "future edit",
                    self.regroup(steward, &team, new(), &rename("4")),
                ),
                (
                    "stale archive",
                    self.retire(steward, &team, new(), &close("2")),
                ),
            ],
        )
        .await;

        // Only an owner manages groups, on a retry as well, and no agent does.
        let scope = "members.manage";
        let manager = self.bearer(steward, &steward.principal, scope).await;
        let narrow = self
            .bearer(steward, &steward.principal, "workspace.read")
            .await;
        let worker = self.agent(steward, None).await;
        let worker = self.bearer(steward, &worker, scope).await;
        let by_token = |issued: &Value, path: &str, key: Uuid, body: &Value| {
            let url = format!("/v1/workspaces/{}/groups/{path}", self.workspace);
            let request = if path.ends_with("/archive") {
                self.hub.post(&url)
            } else {
                self.hub.patch(&url)
            };
            request
                .bearer_auth(issued["token"].as_str().unwrap())
                .header("Idempotency-Key", key.to_string())
                .json(body)
        };
        let shut = format!("{team}/archive");
        let again = by_token(&manager, &team, key, &wanted)
            .send()
            .await
            .unwrap();
        assert_eq!(json_ok(again, ok).await, first);
        self.refuse(
            forbidden,
            "permission_denied",
            vec![
                (
                    "edit by narrow token",
                    by_token(&narrow, &team, new(), &rename("3")),
                ),
                (
                    "retry by narrow token",
                    by_token(&narrow, &team, key, &wanted),
                ),
                (
                    "archive by narrow token",
                    by_token(&narrow, &shut, new(), &close("3")),
                ),
                (
                    "edit by agent",
                    by_token(&worker, &team, new(), &rename("3")),
                ),
                (
                    "archive by agent",
                    by_token(&worker, &shut, new(), &close("3")),
                ),
                (
                    "edit by admin",
                    self.regroup(peer, &team, new(), &rename("3")),
                ),
                (
                    "archive by admin",
                    self.retire(peer, &team, new(), &close("3")),
                ),
                (
                    "edit by member",
                    self.regroup(reader, &team, new(), &rename("3")),
                ),
                (
                    "edit unknown by member",
                    self.regroup(reader, &unknown, new(), &rename("3")),
                ),
            ],
        )
        .await;
        self.sql(ADMIN, &steward.principal).await;
        self.refuse(
            forbidden,
            "permission_denied",
            vec![
                (
                    "retry by a former owner",
                    self.regroup(steward, &team, key, &wanted),
                ),
                (
                    "retry by their token",
                    by_token(&manager, &team, key, &wanted),
                ),
            ],
        )
        .await;
        self.sql(OWNER, &steward.principal).await;
        assert_eq!(self.group_state().await["groups"], before["groups"]);

        // A write that waited for the workspace clock decides on what was committed
        // meanwhile.
        for request in [
            self.regroup(steward, &team, new(), &rename("3")),
            self.retire(steward, &team, new(), &close("3")),
        ] {
            let raced = self.race(request, Some((ADMIN, &steward.principal))).await;
            json_error(raced, forbidden, "permission_denied").await;
            self.sql(OWNER, &steward.principal).await;
        }
        let raced = self
            .race(
                naming(owner, &team, "3", &[&peer.principal]),
                Some((REMOVE, &peer.principal)),
            )
            .await;
        json_error(raced, unprocessable, reference).await;
        self.sql(REJOIN, &peer.principal).await;
        for (revision, archive) in [("3", false), ("4", true)] {
            let request = if archive {
                self.retire(owner, &team, new(), &close(revision))
            } else {
                self.regroup(owner, &team, new(), &rename(revision))
            };
            let raced = self.race(request, Some((RAISE, &team))).await;
            json_error(raced, conflict, "revision_conflict").await;
        }
        assert_eq!(stored(&team).await, json!([low, high]));

        // Bodies outside the schema, a browser without its proof, and no key.
        let before = self.group_state().await;
        let base = |extra: Value| {
            let mut body = json!({ "expected_revision": "5" });
            let fields = body.as_object_mut().unwrap();
            fields.extend(extra.as_object().unwrap().clone());
            body.to_string()
        };
        let crowd: Vec<String> = (0..101).map(|_| new().to_string()).collect();
        let edits = [
            String::new(),
            "null".to_owned(),
            r#"["5"]"#.to_owned(),
            json!({ "name": "bad" }).to_string(),
            json!({ "expected_revision": 5, "name": "bad" }).to_string(),
            json!({ "expected_revision": "0", "name": "bad" }).to_string(),
            json!({ "expected_revision": "05", "name": "bad" }).to_string(),
            base(json!({ "name": "" })),
            base(json!({ "name": null })),
            base(json!({ "name": "x".repeat(201) })),
            base(json!({ "name": "b\u{0}d" })),
            base(json!({ "reason": "bad" })),
            base(json!({ "member_principal_ids": null })),
            base(json!({ "member_principal_ids": low })),
            base(json!({ "member_principal_ids": [low, low] })),
            base(json!({ "member_principal_ids": [low.replace('-', "")] })),
            base(json!({ "member_principal_ids": crowd })),
        ];
        let archives = [
            String::new(),
            base(json!({})),
            json!({ "reason": "bad" }).to_string(),
            base(json!({ "reason": "" })),
            base(json!({ "reason": null })),
            base(json!({ "reason": "x".repeat(1001) })),
            base(json!({ "reason": "bad", "name": "bad" })),
        ];
        let edits = edits
            .into_iter()
            .map(|body| (self.regroup(owner, &team, new(), &Value::Null), body));
        let archives = archives
            .into_iter()
            .map(|body| (self.retire(owner, &team, new(), &Value::Null), body));
        for (request, body) in edits.chain(archives) {
            let response = request.body(body.clone()).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
            json_error(response, StatusCode::BAD_REQUEST, "invalid_request").await;
        }
        let url = format!("/v1/workspaces/{}/groups/{team}", self.workspace);
        for (request, body) in [
            (self.hub.patch(&url), rename("5")),
            (self.hub.post(&format!("{url}/archive")), close("5")),
        ] {
            let keyed = request
                .json(&body)
                .header("Idempotency-Key", new().to_string());
            let anonymous = keyed.try_clone().unwrap();
            let forged = keyed
                .header("Cookie", &owner.cookie)
                .header("Origin", ORIGIN);
            for (request, status, code) in [
                (
                    anonymous,
                    StatusCode::UNAUTHORIZED,
                    "authentication_required",
                ),
                (forged, forbidden, "csrf_failed"),
            ] {
                json_error(request.send().await.unwrap(), status, code).await;
            }
        }
        json_error(
            self.signed(owner, &format!("/groups/{team}/archive"), close("5"))
                .send()
                .await
                .unwrap(),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;
        assert_eq!(self.group_state().await, before);
        self.sql(ADMIN, &steward.principal).await;
    }

    async fn agent(&self, who: &Person, parent: Option<&str>) -> String {
        let request = self.register(who, parent);
        json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn register(&self, who: &Person, parent: Option<&str>) -> reqwest::RequestBuilder {
        let path = parent.map_or("/agents".to_owned(), |id| format!("/agents/{id}/children"));
        self.signed(
            who,
            &path,
            json!({ "display_name": "Lineage", "authority": { "scopes": [] } }),
        )
    }

    async fn holds(&self, sql: &'static str, id: &str) -> bool {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(self.admin)
            .await
            .unwrap()
    }

    /// Child registration, and what a child may do once its lineage changes.
    /// Mismatches are collected, so one run shows every open path.
    async fn lineage(&self) {
        const STOP: &str = "UPDATE aw.agents SET lifecycle = 'stopped' WHERE agent_id = $1::uuid";
        const START: &str = "UPDATE aw.agents SET lifecycle = 'active' WHERE agent_id = $1::uuid";
        const EXPIRE: &str = "UPDATE aw.agents
            SET lifetime_ends_at = created_at + interval '1 microsecond' WHERE agent_id = $1::uuid";
        const ENDLESS: &str =
            "UPDATE aw.agents SET lifetime_ends_at = NULL WHERE agent_id = $1::uuid";
        const DAY: &str = "UPDATE aw.agents
            SET lifetime_ends_at = created_at + interval '24 hours' WHERE agent_id = $1::uuid";
        const DISABLE: &str = "UPDATE aw.principals SET disabled_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const ENABLE: &str =
            "UPDATE aw.principals SET disabled_at = NULL WHERE principal_id = $1::uuid";

        let (owner, reader) = (&self.owner, &self.reader);
        let mut wrong = Vec::new();
        let mut check = async |label: String,
                               request: reqwest::RequestBuilder,
                               status: StatusCode,
                               code: &str| {
            let response = request.send().await.unwrap();
            let actual = response.status();
            let body = response.json::<Value>().await.unwrap();
            if actual != status || (!code.is_empty() && body["error"]["code"] != code) {
                wrong.push(format!("{label}: {actual} {body}"));
            }
            body
        };
        let (missing, unauthorized) = (StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED);

        // Only the owner of a live parent may register a child under it.
        let root = self.agent(owner, None).await;
        let unknown = Uuid::new_v4().to_string();
        for (label, who, parent) in [
            ("foreign parent", reader, &root),
            (
                "workspace owner, foreign parent",
                owner,
                &self.agent(reader, None).await,
            ),
            ("unknown parent", owner, &unknown),
        ] {
            let request = self.register(who, Some(parent));
            check(label.to_owned(), request, missing, "not_found").await;
        }
        for (label, lose, restore) in [
            ("stopped parent", STOP, START),
            ("expired parent", EXPIRE, ENDLESS),
            ("disabled parent", DISABLE, ENABLE),
        ] {
            self.sql(lose, &root).await;
            let request = self.register(owner, Some(&root));
            check(label.to_owned(), request, missing, "not_found").await;
            self.sql(restore, &root).await;
        }
        let raced = self.race(self.register(owner, Some(&root)), Some((STOP, &root)));
        let raced = raced.await.status();
        self.sql(START, &root).await;

        // A child lasts 24 hours, and never longer than its parent.
        let child = self.agent(owner, Some(&root)).await;
        let day = self
            .holds(
                "SELECT COALESCE(lifetime_ends_at = created_at + interval '24 hours', FALSE)
                 FROM aw.agents WHERE agent_id = $1::uuid",
                &child,
            )
            .await;
        let brief = self.agent(owner, None).await;
        self.sql(
            "UPDATE aw.agents SET lifetime_ends_at = created_at + interval '1 hour'
             WHERE agent_id = $1::uuid",
            &brief,
        )
        .await;
        let within = self
            .holds(
                "SELECT COALESCE(c.lifetime_ends_at = p.lifetime_ends_at, FALSE)
                 FROM aw.agents c JOIN aw.agents p ON p.agent_id = c.parent_agent_id
                 WHERE c.agent_id = $1::uuid",
                &self.agent(owner, Some(&brief)).await,
            )
            .await;

        // A credential ends with the child, whatever was asked for.
        const BOUNDED: &str = "SELECT t.expires_at <= a.created_at + interval '24 hours'
            FROM aw.api_tokens t JOIN aw.agents a ON a.agent_id = t.principal_id
            WHERE t.api_token_id = $1::uuid";
        let credential = |issued: &Value| {
            issued["credential"]["credential_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let issued = self.bearer(owner, &child, "tasks.create").await;
        let mut bounded = self.holds(BOUNDED, &credential(&issued)).await;
        // A credential issued before this bound existed is cut when rotated.
        let old = self.bearer(owner, &child, "tasks.create").await;
        self.sql(
            "UPDATE aw.api_tokens SET expires_at = created_at + interval '7 days'
             WHERE api_token_id = $1::uuid",
            &credential(&old),
        )
        .await;
        let rotate = |id: String| {
            self.signed(
                owner,
                &format!("/credentials/{id}/rotate"),
                json!({ "expected_revision": "1", "reason": "lineage" }),
            )
        };
        let rotated = rotate(credential(&old)).send().await.unwrap();
        let rotated = json_ok(rotated, StatusCode::OK).await;
        bounded &= self.holds(BOUNDED, &credential(&rotated)).await;

        let project = self.project(owner, "restricted").await;
        for agent in [&brief, &child] {
            self.granted(self.grant(owner, &project, agent, &["projects.read", "tasks.create"]))
                .await;
        }
        let write = |issued: &Value| {
            self.token(
                issued["token"].as_str().unwrap(),
                "/tasks",
                json!({ "project_id": project, "title": "Child work", "description": "Lineage",
                    "priority": 0, "acceptance_criteria": ["recorded"] }),
            )
            .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let session = self.bearer(owner, &child, "agents.session").await;
        let open = || {
            self.token(
                session["token"].as_str().unwrap(),
                &format!("/agents/{child}/sessions"),
                json!({ "negotiation": { "client_kind": "cli", "client_version": "lineage",
                    "versions": ["1.0"], "capabilities": [] } }),
            )
            .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let issue = || {
            self.signed(
                owner,
                "/credentials",
                json!({ "principal_id": child, "authority": { "scopes": ["tasks.create"] },
                    "expires_at": self.expires }),
            )
        };
        let created = StatusCode::CREATED;
        check("live child write".to_owned(), write(&issued), created, "").await;
        check("live child session".to_owned(), open(), created, "").await;

        // The end of the child, or of what it derives from, ends its authority at once.
        for (label, agent, lose, restore) in [
            ("stopped child", &child, STOP, START),
            ("expired child", &child, EXPIRE, DAY),
            (
                "child registered before lifetimes were stored",
                &child,
                "UPDATE aw.agents SET created_at = created_at - interval '25 hours',
                    lifetime_ends_at = NULL WHERE agent_id = $1::uuid",
                "UPDATE aw.agents SET created_at = created_at + interval '25 hours',
                    lifetime_ends_at = created_at + interval '49 hours' WHERE agent_id = $1::uuid",
            ),
            ("disabled parent", &root, DISABLE, ENABLE),
            ("expired parent", &root, EXPIRE, ENDLESS),
        ] {
            self.sql(lose, agent).await;
            let id = credential(&issued);
            for (path, request, status, code) in [
                ("write", write(&issued), unauthorized, "invalid_credential"),
                ("session", open(), unauthorized, "invalid_credential"),
                ("issue", issue(), missing, "not_found"),
                ("rotate", rotate(id.clone()), missing, "not_found"),
            ] {
                check(format!("{label}, {path}"), request, status, code).await;
            }
            // Keep the credential usable for the next case when a rotation got through.
            self.sql(
                "UPDATE aw.api_tokens SET revoked_at = NULL WHERE api_token_id = $1::uuid",
                &id,
            )
            .await;
            self.sql(restore, agent).await;
        }
        // A credential cut to the lifetime ends with it, and then rotates like any expired one.
        self.sql(EXPIRE, &child).await;
        self.sql(
            "UPDATE aw.api_tokens SET expires_at = created_at + interval '1 microsecond'
             WHERE api_token_id = $1::uuid",
            &credential(&rotated),
        )
        .await;
        check(
            "rotation after the lifetime".to_owned(),
            rotate(credential(&rotated)),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        self.sql(DAY, &child).await;
        // A child registered under the agent of another member has no authority.
        sqlx::query(
            "UPDATE aw.principals SET owner_principal_id = $2::uuid WHERE principal_id = $1::uuid",
        )
        .bind(&root)
        .bind(&reader.principal)
        .execute(self.admin)
        .await
        .unwrap();
        let label = "child of a foreign parent";
        check(
            label.to_owned(),
            write(&issued),
            unauthorized,
            "invalid_credential",
        )
        .await;
        sqlx::query(
            "UPDATE aw.principals SET owner_principal_id = $2::uuid WHERE principal_id = $1::uuid",
        )
        .bind(&root)
        .bind(&owner.principal)
        .execute(self.admin)
        .await
        .unwrap();
        // A parent that merely finished does not cascade to an independent child.
        self.sql(STOP, &root).await;
        check(
            "child of a stopped parent".to_owned(),
            write(&issued),
            created,
            "",
        )
        .await;
        let own = self.bearer(owner, &brief, "tasks.create").await;
        self.sql(STOP, &brief).await;
        let label = "stopped root agent";
        check(
            label.to_owned(),
            write(&own),
            unauthorized,
            "invalid_credential",
        )
        .await;
        self.sql(START, &root).await;
        // The state that counts is the one under the workspace clock.
        let late = self
            .race(write(&issued), Some((STOP, &child)))
            .await
            .status();
        self.sql(START, &child).await;

        // A child that may no longer act frees its slot, although its row stays `active`.
        const LEGACY_EXPIRE: &str = "UPDATE aw.agents
            SET created_at = created_at - interval '25 hours', lifetime_ends_at = NULL
            WHERE agent_id = $1::uuid";
        let refused = (StatusCode::BAD_REQUEST, "invalid_request");
        let crowded = self.agent(owner, None).await;
        let mut children = Vec::new();
        for _ in 0..10 {
            children.push(self.agent(owner, Some(&crowded)).await);
        }
        for (label, end, ended) in [
            ("expired", EXPIRE, &children[0]),
            (
                "expired without a stored lifetime",
                LEGACY_EXPIRE,
                &children[1],
            ),
            ("disabled", DISABLE, &children[2]),
        ] {
            let next = || self.register(owner, Some(&crowded));
            let full = format!("eleventh child before one is {label}");
            check(full, next(), refused.0, refused.1).await;
            self.sql(end, ended).await;
            let freed = format!("child in the slot of one {label}");
            check(freed, next(), created, "").await;
        }

        // The descendant caps count the whole tree, not the subtree of the parent.
        let sibling = self.agent(owner, Some(&root)).await;
        let fill = async |count: i32, lifecycle: &str| {
            sqlx::query(
                "WITH made AS (
                    INSERT INTO aw.principals (workspace_id, principal_id, kind, owner_principal_id, created_at)
                    SELECT workspace_id, gen_random_uuid(), 'agent', owner_principal_id, now()
                    FROM aw.principals, generate_series(1, $2) WHERE principal_id = $1::uuid
                    RETURNING workspace_id, principal_id
                 ) SELECT count(*) FROM made",
            )
            .bind(&sibling)
            .bind(count)
            .execute(self.admin)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO aw.agents (workspace_id, agent_id, parent_agent_id, display_name,
                    lifecycle, lifetime_ends_at, revision, created_at)
                 SELECT workspace_id, principal_id, $1::uuid, 'Filler', $2,
                    created_at + interval '24 hours', 1, created_at
                 FROM aw.principals p WHERE kind = 'agent'
                   AND NOT EXISTS (SELECT 1 FROM aw.agents a WHERE a.agent_id = p.principal_id)",
            )
            .bind(&sibling)
            .bind(lifecycle)
            .execute(self.admin)
            .await
            .unwrap();
        };
        let under = || self.register(owner, Some(&child));
        // The root already has two children.
        fill(47, "active").await;
        check("fiftieth active".to_owned(), under(), created, "").await;
        const EXPIRE_ONE: &str = "UPDATE aw.agents
            SET lifetime_ends_at = created_at + interval '1 microsecond'
            WHERE agent_id = (SELECT agent_id FROM aw.agents WHERE parent_agent_id = $1::uuid
                AND lifetime_ends_at > clock_timestamp() LIMIT 1)";
        const LEGACY_EXPIRE_ONE: &str = "UPDATE aw.agents
            SET created_at = created_at - interval '25 hours', lifetime_ends_at = NULL
            WHERE agent_id = (SELECT agent_id FROM aw.agents WHERE parent_agent_id = $1::uuid
                AND lifetime_ends_at > clock_timestamp() LIMIT 1)";
        for (label, end) in [
            ("expired", EXPIRE_ONE),
            ("expired without a stored lifetime", LEGACY_EXPIRE_ONE),
            // Its fillers keep their own lifetime, but cannot outlive it.
            ("under an expired agent", EXPIRE),
        ] {
            let full = format!("fifty-first active before one is {label}");
            check(full, under(), refused.0, refused.1).await;
            self.sql(end, &sibling).await;
            let freed = format!("descendant in the slot of one {label}");
            check(freed, under(), created, "").await;
        }
        sqlx::query("UPDATE aw.agents SET lifecycle = 'stopped' WHERE display_name = 'Filler'")
            .execute(self.admin)
            .await
            .unwrap();
        fill(46, "stopped").await;
        check("hundredth registered".to_owned(), under(), created, "").await;
        check(
            "hundred and first registered".to_owned(),
            under(),
            refused.0,
            refused.1,
        )
        .await;

        assert!(wrong.is_empty(), "lineage: {wrong:#?}");
        assert_eq!(raced, missing, "parent stopped while registration waited");
        assert!(day, "a child has no 24-hour lifetime");
        assert!(within, "a child outlives its parent");
        assert!(bounded, "a child credential outlives the child");
        assert_eq!(late, unauthorized, "child stopped while its write waited");
    }

    /// Everything a refused identity write must leave alone.
    async fn records(&self) -> String {
        sqlx::query_scalar(
            "SELECT concat_ws(' ',
                (SELECT concat(count(*), '/', count(revoked_at)) FROM aw.api_tokens),
                (SELECT concat(count(*), '/', count(revoked_at)) FROM aw.invitations),
                (SELECT concat(count(*), '/', count(removed_at)) FROM aw.memberships),
                (SELECT count(*) FROM aw.projects), (SELECT count(*) FROM aw.project_grants),
                (SELECT count(*) FROM aw.agents), (SELECT count(*) FROM aw.agent_sessions),
                (SELECT concat(count(*), '/', sum(revision)) FROM aw.workspaces),
                (SELECT authz_epoch FROM aw.workspace_clocks WHERE workspace_id = $1::uuid))",
        )
        .bind(self.workspace)
        .fetch_one(self.admin)
        .await
        .unwrap()
    }

    /// An identity write that waited for the workspace clock decides on the authority
    /// its actor holds then. Mismatches are collected, so one run shows every open path.
    async fn rechecks(&self) {
        const ROLE_OWNER: &str =
            "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";
        const VIEWER: &str =
            "UPDATE aw.memberships SET role = 'viewer' WHERE principal_id = $1::uuid";
        const REMOVE: &str = "UPDATE aw.memberships SET removed_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const REJOIN: &str =
            "UPDATE aw.memberships SET removed_at = NULL WHERE principal_id = $1::uuid";
        const LOG_OUT: &str = "UPDATE aw.web_sessions SET revoked_at = clock_timestamp()
            WHERE revoked_at IS NULL AND user_id =
                (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const LOG_IN: &str = "UPDATE aw.web_sessions SET revoked_at = NULL WHERE user_id =
                (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const DISABLE: &str = "UPDATE aw.human_users SET disabled_at = clock_timestamp()
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const ENABLE: &str = "UPDATE aw.human_users SET disabled_at = NULL
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const REVOKE: &str = "UPDATE aw.api_tokens SET revoked_at = clock_timestamp()
            WHERE api_token_id = $1::uuid";
        const RESTORE: &str =
            "UPDATE aw.api_tokens SET revoked_at = NULL WHERE api_token_id = $1::uuid";

        let actor = &self.steward;
        let who = actor.principal.as_str();
        self.sql(ROLE_OWNER, who).await;
        let field = |body: &Value, name: &str| body[name].as_str().unwrap().to_owned();
        let credential = |body: &Value| field(&body["credential"], "credential_id");
        let rotated = credential(&self.bearer(actor, who, "workspace.read").await);
        let revoked = credential(&self.bearer(actor, who, "workspace.read").await);
        let parent = self.agent(actor, None).await;
        let invitation = json!({ "email": "raced@example.test", "role": "viewer" });
        let pending = json_ok(
            self.signed(actor, "/invitations", invitation.clone())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let pending = field(&pending["invitation"], "invitation_id");
        let revision: String = sqlx::query_scalar(
            "SELECT revision::text FROM aw.workspaces WHERE workspace_id = $1::uuid",
        )
        .bind(self.workspace)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let reason = json!({ "expected_revision": "1", "reason": "raced" });
        let agent = json!({ "display_name": "Raced", "authority": { "scopes": [] } });
        // The web-session operations come first; a bearer may call the others.
        let writes = [
            (
                "issue credential",
                "/credentials".to_owned(),
                json!({ "principal_id": who, "authority": { "scopes": ["workspace.read"] },
                    "expires_at": self.expires }),
            ),
            ("create invitation", "/invitations".to_owned(), invitation),
            (
                "rotate credential",
                format!("/credentials/{rotated}/rotate"),
                reason.clone(),
            ),
            (
                "revoke credential",
                format!("/credentials/{revoked}/revoke"),
                reason.clone(),
            ),
            (
                "revoke invitation",
                format!("/invitations/{pending}/revoke"),
                reason.clone(),
            ),
            (
                "create project",
                "/projects".to_owned(),
                json!({ "name": "Raced", "review_policy": {} }),
            ),
            (
                "patch workspace",
                String::new(),
                json!({ "expected_revision": revision, "name": "Raced" }),
            ),
            ("register agent", "/agents".to_owned(), agent.clone()),
            (
                "register child",
                format!("/agents/{parent}/children"),
                agent,
            ),
            (
                "revoke member",
                format!("/members/{}/revoke", self.peer.principal),
                reason,
            ),
        ];
        let request = |path: &str, body: &Value| {
            let url = format!("{}/v1/workspaces/{}{path}", self.hub.base, self.workspace);
            let method = if path.is_empty() {
                reqwest::Method::PATCH
            } else {
                reqwest::Method::POST
            };
            self.hub
                .client
                .request(method, url)
                .header("X-AW-Version", "1.0")
                .json(body)
        };
        let sign = |request: reqwest::RequestBuilder| {
            request
                .header("Origin", ORIGIN)
                .header("Cookie", &actor.cookie)
                .header("X-AW-CSRF", &actor.csrf)
        };
        let manager = json_ok(
            self.signed(
                actor,
                "/credentials",
                json!({ "principal_id": who, "expires_at": self.expires,
                    "authority": { "scopes": ["workspace.manage", "members.manage",
                        "projects.manage", "agents.register", "agents.spawn"] } }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let (manager_id, manager) = (credential(&manager), field(&manager, "token"));

        let unauthorized = (StatusCode::UNAUTHORIZED, "invalid_credential");
        let denied = (StatusCode::FORBIDDEN, "permission_denied");
        let missing = (StatusCode::NOT_FOUND, "not_found");
        let mut wrong = Vec::new();
        let mut check = async |label: String, response: Response, before: String, expected| {
            let status = response.status();
            let body = response.json::<Value>().await.unwrap();
            let code = body["error"]["code"].as_str().unwrap_or("").to_owned();
            if (status, code.as_str()) != expected || self.records().await != before {
                wrong.push(format!("{label}: {status} {code}"));
            }
        };
        for (label, lose, restore, account, refused) in [
            ("removed", REMOVE, REJOIN, None, missing),
            ("demoted", VIEWER, ROLE_OWNER, None, denied),
            ("logged out", LOG_OUT, LOG_IN, Some(who), unauthorized),
            ("disabled", DISABLE, ENABLE, Some(who), unauthorized),
        ] {
            for (name, path, body) in &writes {
                let before = self.records().await;
                let raced = sign(request(path, body));
                let response = self.race_account(raced, Some((lose, who)), account).await;
                self.sql(restore, who).await;
                check(format!("{name}, {label}"), response, before, refused).await;
            }
        }
        for (label, lose, restore, id, account, refused) in [
            (
                "revoked",
                REVOKE,
                RESTORE,
                manager_id.as_str(),
                None,
                unauthorized,
            ),
            ("removed", REMOVE, REJOIN, who, None, missing),
            ("demoted", VIEWER, ROLE_OWNER, who, None, denied),
            ("disabled", DISABLE, ENABLE, who, Some(who), unauthorized),
        ] {
            for (name, path, body) in &writes[4..] {
                let before = self.records().await;
                let raced = request(path, body).bearer_auth(&manager);
                let response = self.race_account(raced, Some((lose, id)), account).await;
                self.sql(restore, id).await;
                check(format!("{name}, token, {label}"), response, before, refused).await;
            }
        }

        // Creating a workspace has no clock to wait for, only the account.
        let create = || {
            sign(self.hub.post("/v1/workspaces"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({ "name": "Raced" }))
        };
        for (label, lose, restore) in [
            ("logged out", LOG_OUT, LOG_IN),
            ("disabled", DISABLE, ENABLE),
        ] {
            let before = self.records().await;
            let response = self
                .race_account(create(), Some((lose, who)), Some(who))
                .await;
            self.sql(restore, who).await;
            check(
                format!("create workspace, {label}"),
                response,
                before,
                unauthorized,
            )
            .await;
        }

        // An agent session needs the scope and the current membership of the owner.
        let worker = self.bearer(actor, &parent, "agents.session").await;
        let unscoped = self.bearer(actor, &parent, "workspace.read").await;
        let open = |issued: &Value| {
            self.token(
                issued["token"].as_str().unwrap(),
                &format!("/agents/{parent}/sessions"),
                json!({ "negotiation": { "client_kind": "cli", "client_version": "raced",
                    "versions": ["1.0"], "capabilities": [] } }),
            )
            .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let before = self.records().await;
        let response = open(&unscoped).send().await.unwrap();
        check(
            "open session without the scope".to_owned(),
            response,
            before,
            denied,
        )
        .await;
        let worker_id = credential(&worker);
        for (label, lose, restore, id, refused) in [
            (
                "token revoked",
                REVOKE,
                RESTORE,
                worker_id.as_str(),
                unauthorized,
            ),
            ("owner removed", REMOVE, REJOIN, who, denied),
            ("owner demoted", VIEWER, ROLE_OWNER, who, denied),
        ] {
            let before = self.records().await;
            let response = self.race(open(&worker), Some((lose, id))).await;
            self.sql(restore, id).await;
            check(format!("open session, {label}"), response, before, refused).await;
        }
        assert!(wrong.is_empty(), "stale authority: {wrong:#?}");

        // The same writes succeed after the wait when nothing changed.
        json_ok(self.race(open(&worker), None).await, StatusCode::CREATED).await;
        json_ok(create().send().await.unwrap(), StatusCode::CREATED).await;
        for (name, path, body) in &writes {
            let response = self.race(sign(request(path, body)), None).await;
            assert!(
                response.status().is_success(),
                "{name}: {}",
                response.status()
            );
        }
    }

    /// What an agent may do depends on its owner: an enabled account with an active
    /// membership. A session also needs a contract version the Hub speaks.
    /// Mismatches are collected, so one run shows every open path.
    async fn owners(&self) {
        const DISABLE: &str = "UPDATE aw.human_users SET disabled_at = clock_timestamp()
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const ENABLE: &str = "UPDATE aw.human_users SET disabled_at = NULL
            WHERE user_id = (SELECT user_id FROM aw.principals WHERE principal_id = $1::uuid)";
        const REVIVE: &str =
            "UPDATE aw.api_tokens SET revoked_at = NULL WHERE api_token_id = $1::uuid";
        const REVOKED: &str =
            "SELECT revoked_at IS NOT NULL FROM aw.api_tokens WHERE api_token_id = $1::uuid";

        let (owner, member) = (&self.owner, &self.reader);
        let agent = self.agent(member, None).await;
        let child = self.agent(member, Some(&agent)).await;
        let unrelated = self.agent(owner, None).await;
        let project = self.project(owner, "restricted").await;
        for principal in [&agent, &child, &member.principal] {
            let scopes = &["projects.read", "tasks.create"];
            self.granted(self.grant(owner, &project, principal, scopes))
                .await;
        }
        let writer = self.bearer(member, &agent, "tasks.create").await;
        let descendant = self.bearer(member, &child, "tasks.create").await;
        let human = self.bearer(member, &member.principal, "tasks.create").await;
        let reading = self
            .bearer(member, &member.principal, "workspace.read")
            .await;
        let session = self.bearer(member, &agent, "agents.session").await;
        let negotiator = self.bearer(member, &agent, "workspace.read").await;
        let kept = self.bearer(owner, &unrelated, "agents.session").await;
        let token = |issued: &Value| issued["token"].as_str().unwrap().to_owned();
        let id = |issued: &Value| {
            issued["credential"]["credential_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let write = |issued: &Value| {
            self.token(
                &token(issued),
                "/tasks",
                json!({ "project_id": project, "title": "Owned work", "description": "Owner",
                    "priority": 0, "acceptance_criteria": ["recorded"] }),
            )
            .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let open = |versions: Option<Value>| {
            let mut negotiation =
                json!({ "client_kind": "cli", "client_version": "owned", "capabilities": [] });
            if let Some(versions) = versions {
                negotiation["versions"] = versions;
            }
            self.token(
                &token(&session),
                &format!("/agents/{agent}/sessions"),
                json!({ "negotiation": negotiation }),
            )
            .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let current = || open(Some(json!(["1.0"])));
        let read = || {
            self.hub
                .get(&format!("/v1/workspaces/{}", self.workspace))
                .bearer_auth(token(&reading))
        };
        let requests = || {
            vec![
                ("agent write", write(&writer), StatusCode::CREATED),
                ("child write", write(&descendant), StatusCode::CREATED),
                ("agent session", current(), StatusCode::CREATED),
                ("human write", write(&human), StatusCode::CREATED),
                ("human read", read(), StatusCode::OK),
            ]
        };
        let mut wrong = Vec::new();
        let mut check = async |label: String,
                               request: reqwest::RequestBuilder,
                               status: StatusCode,
                               code: &str| {
            let response = request.send().await.unwrap();
            let actual = response.status();
            let body = response.json::<Value>().await.unwrap();
            if actual != status || (!code.is_empty() && body["error"]["code"] != code) {
                wrong.push(format!("{label}: {actual} {}", body["error"]["code"]));
            }
        };
        let unauthorized = StatusCode::UNAUTHORIZED;

        // `openAgentSession` judges the offered versions like `negotiateClient`.
        for (versions, status, code) in [
            (json!(["1.1", "1.0"]), StatusCode::CREATED, ""),
            (
                json!(["1.1"]),
                StatusCode::NOT_ACCEPTABLE,
                "version_unsupported",
            ),
            (json!(["2.0"]), StatusCode::BAD_REQUEST, "invalid_request"),
            (json!([]), StatusCode::BAD_REQUEST, "invalid_request"),
        ] {
            let label = format!("session offering {versions}");
            check(label, open(Some(versions.clone())), status, code).await;
            let status = if status.is_success() {
                StatusCode::OK
            } else {
                status
            };
            let offer = json!({ "client_kind": "cli", "client_version": "owned",
                "capabilities": [], "versions": versions });
            let label = format!("negotiation offering {versions}");
            let negotiate = self.token(&token(&negotiator), "/negotiate", offer);
            check(label, negotiate, status, code).await;
        }
        for (label, versions) in [
            ("no versions", None),
            ("one version", Some(json!("1.0"))),
            ("a number", Some(json!(["1.0", 1]))),
        ] {
            let label = format!("session offering {label}");
            let refused = StatusCode::BAD_REQUEST;
            check(label, open(versions), refused, "invalid_request").await;
        }

        for (label, request, status) in requests() {
            check(format!("{label}, enabled"), request, status, "").await;
        }
        // Authenticated while enabled, refused by what the write finds under its locks.
        let who = member.principal.as_str();
        let mut late = Vec::new();
        for (label, request) in [
            ("agent write", write(&writer)),
            ("agent session", current()),
        ] {
            let raced = self.race_account(request, Some((DISABLE, who)), Some(who));
            let status = raced.await.status();
            self.sql(ENABLE, who).await;
            if status != unauthorized {
                late.push(format!("{label}: {status}"));
            }
        }
        self.sql(DISABLE, &member.principal).await;
        for (label, request, _) in requests() {
            let label = format!("{label}, account disabled");
            check(label, request, unauthorized, "invalid_credential").await;
        }
        self.sql(ENABLE, &member.principal).await;
        for (label, request, status) in requests() {
            check(format!("{label}, enabled again"), request, status, "").await;
        }

        // Removal ends the tokens of the member and of every agent they own.
        let removal = self.signed(
            owner,
            &format!("/members/{}/revoke", member.principal),
            json!({ "expected_revision": "1", "reason": "removed" }),
        );
        json_ok(removal.send().await.unwrap(), StatusCode::OK).await;
        let mut live = Vec::new();
        for (label, issued) in [
            ("agent", &writer),
            ("child", &descendant),
            ("session", &session),
            ("human", &human),
        ] {
            if !self.holds(REVOKED, &id(issued)).await {
                live.push(label);
            }
        }
        assert!(!self.holds(REVOKED, &id(&kept)).await);
        for (label, request, _) in requests() {
            let label = format!("{label}, member removed");
            check(label, request, unauthorized, "invalid_credential").await;
        }
        // A token that outlived an earlier removal does not authenticate either.
        for issued in [&writer, &session] {
            sqlx::query(REVIVE)
                .bind(id(issued))
                .execute(self.admin)
                .await
                .unwrap();
        }
        for (label, request) in [
            ("agent write", write(&writer)),
            ("agent session", current()),
        ] {
            let label = format!("{label}, surviving token of a removed member");
            check(label, request, unauthorized, "invalid_credential").await;
        }
        assert!(
            wrong.is_empty() && live.is_empty() && late.is_empty(),
            "owner authority: {wrong:#?}, live tokens: {live:?}, disabled while waiting: {late:?}"
        );
    }

    /// Marking a delivery received or read. There is no delivery writer yet, so the
    /// items are inserted directly.
    async fn inbox_marks(&self) {
        const HIDE: &str = "UPDATE aw.tasks SET archived_at = now() WHERE task_id = $1::uuid";
        const SHOW: &str = "UPDATE aw.tasks SET archived_at = NULL WHERE task_id = $1::uuid";
        const ROLE: &str =
            "UPDATE aw.memberships SET role = 'viewer' WHERE principal_id = $1::uuid";
        let (owner, reader) = (&self.owner, &self.reader);
        let task = |project: String| async move {
            let request = self.signed(
                owner,
                "/tasks",
                json!({ "project_id": project, "title": "Addressed", "description": "Inbox",
                    "priority": 0, "acceptance_criteria": ["recorded"] }),
            );
            let request = request.header("Idempotency-Key", Uuid::new_v4().to_string());
            json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["task_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let open = task(self.project(owner, "workspace").await).await;
        let closed = task(self.project(owner, "restricted").await).await;
        let agent = self.agent(reader, None).await;
        let child = self.agent(reader, Some(&agent)).await;
        let event: String = sqlx::query_scalar(
            "SELECT event_id::text FROM aw.outbox_events
             WHERE aggregate_id = $1::uuid AND event_type = 'task.changed'",
        )
        .bind(&open)
        .fetch_one(self.admin)
        .await
        .unwrap();
        let deliver = |recipient: &str, task: &str, event: Option<&str>| {
            let id = Uuid::new_v4().to_string();
            let insert = sqlx::query(
                "INSERT INTO aw.inbox_items (workspace_id, inbox_item_id, recipient_principal_id,
                     kind, target_type, target_id, event_id, requires_ack, dedup_key, created_at)
                 VALUES ($1::uuid, $2::uuid, $3::uuid, 'event', 'task', $4::uuid, $5::uuid,
                     $5 IS NOT NULL, $2, now())",
            )
            .bind(self.workspace.to_owned())
            .bind(id.clone())
            .bind(recipient.to_owned())
            .bind(task.to_owned())
            .bind(event.map(str::to_owned));
            async move {
                insert.execute(self.admin).await.unwrap();
                id
            }
        };
        let item = deliver(&reader.principal, &open, Some(&event)).await;
        let second = deliver(&reader.principal, &open, None).await;
        let hidden = deliver(&reader.principal, &closed, None).await;
        let foreign = deliver(&owner.principal, &open, None).await;
        let agents = deliver(&agent, &open, None).await;
        let childs = deliver(&child, &open, None).await;
        let unknown = Uuid::new_v4().to_string();

        let token = |principal: &str, scopes: &[&str]| {
            let request = self.signed(
                reader,
                "/credentials",
                json!({ "principal_id": principal, "authority": { "scopes": scopes },
                    "expires_at": self.expires }),
            );
            async move {
                json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["token"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        let all = ["inbox.ack", "inbox.read", "tasks.read"];
        let agent_token = token(&agent, &all).await;
        let child_token = token(&child, &all).await;
        let blind = token(&reader.principal, &["inbox.ack", "tasks.read"]).await;
        let unlinked = token(&reader.principal, &["inbox.ack", "inbox.read"]).await;
        let looking = token(&reader.principal, &["inbox.read", "tasks.read"]).await;

        let path = |id: &str, mark: &str| format!("/inbox/{id}/{mark}");
        let at = |revision: &str| json!({ "expected_revision": revision });
        let keyed = |id: &str, mark: &str, revision: &str, key: Uuid| {
            self.signed(reader, &path(id, mark), at(revision))
                .header("Idempotency-Key", key.to_string())
        };
        let mark = |id: &str, mark: &str, revision: &str| keyed(id, mark, revision, Uuid::new_v4());
        let with = |token: &str, id: &str, mark: &str| {
            self.token(token, &path(id, mark), at("1"))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let ok = |request: reqwest::RequestBuilder| async move {
            json_ok(request.send().await.unwrap(), StatusCode::OK).await
        };
        let conflict = |request: reqwest::RequestBuilder, code: &'static str| async move {
            json_error(request.send().await.unwrap(), StatusCode::CONFLICT, code).await
        };
        let listed = |id: String| async move {
            let request = self
                .hub
                .get(&format!(
                    "/v1/workspaces/{}/inbox?limit=200",
                    self.workspace
                ))
                .header("Cookie", &reader.cookie);
            let page = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
            let items = page["items"].as_array().unwrap().clone();
            items
                .into_iter()
                .find(|item| item["inbox_item_id"] == json!(id))
        };
        let stored = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'items', (SELECT jsonb_agg(to_jsonb(i) ORDER BY i.inbox_item_id)
                              FROM aw.inbox_items i),
                    'events', (SELECT count(*) FROM aw.outbox_events),
                    'receipts', (SELECT count(*) FROM aw.operations))",
            )
            .fetch_one(self.admin)
            .await
            .unwrap()
        };

        // Whatever the inbox does not show this caller is one and the same not_found.
        let before = stored().await;
        assert!(listed(hidden.clone()).await.is_none());
        let mut concealed = Vec::new();
        for kind in ["delivered", "read"] {
            concealed.extend([
                ("unknown", mark(&unknown, kind, "1")),
                ("another recipient", mark(&foreign, kind, "1")),
                ("own agent", mark(&agents, kind, "1")),
                ("hidden target", mark(&hidden, kind, "1")),
                ("hidden target, stale revision", mark(&hidden, kind, "7")),
                ("agent for its owner", with(&agent_token, &item, kind)),
                ("child agent", with(&child_token, &childs, kind)),
                ("no inbox.read", with(&blind, &item, kind)),
                ("no tasks.read", with(&unlinked, &item, kind)),
            ]);
        }
        self.conceal(concealed).await;
        self.refuse(
            StatusCode::FORBIDDEN,
            "permission_denied",
            vec![
                ("no inbox.ack", with(&looking, &item, "delivered")),
                ("no inbox.ack, read", with(&looking, &item, "read")),
                (
                    "no inbox.ack, unknown item",
                    with(&looking, &unknown, "read"),
                ),
            ],
        )
        .await;
        let mut malformed = Vec::new();
        for body in [
            json!({}),
            json!(["1"]),
            json!({ "expected_revision": 1 }),
            json!({ "expected_revision": "0" }),
            json!({ "expected_revision": "01" }),
            json!({ "expected_revision": "1", "read_at": "2026-01-01T00:00:00Z" }),
        ] {
            let request = self
                .signed(reader, &path(&item, "read"), body)
                .header("Idempotency-Key", Uuid::new_v4().to_string());
            malformed.push(("body", request));
        }
        self.refuse(StatusCode::BAD_REQUEST, "invalid_request", malformed)
            .await;
        assert_eq!(stored().await, before, "a refused mark changed something");

        // Receipt is recorded once, and says nothing about reading or processing.
        let fresh = listed(item.clone()).await.unwrap();
        assert_eq!(fresh["event_id"], json!(event));
        let key = Uuid::new_v4();
        let first = keyed(&item, "delivered", "1", key).send().await.unwrap();
        assert!(first.headers().get("idempotent-replay").is_none());
        let received = json_ok(first, StatusCode::OK).await;
        assert_eq!(listed(item.clone()).await.unwrap(), received);
        let mut expected = fresh.clone();
        expected["revision"] = json!("2");
        expected["delivery_status"] = json!("delivered");
        expected["delivered_at"] = received["delivered_at"].clone();
        assert_eq!(received, expected);
        assert!(received["delivered_at"].is_string());
        let after = stored().await;
        let again = keyed(&item, "delivered", "1", key).send().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, StatusCode::OK).await, received);
        conflict(keyed(&item, "read", "1", key), "idempotency_conflict").await;
        conflict(keyed(&item, "delivered", "2", key), "idempotency_conflict").await;
        conflict(mark(&item, "delivered", "1"), "revision_conflict").await;
        conflict(mark(&item, "read", "3"), "revision_conflict").await;
        assert_eq!(stored().await, after);

        // Neither mark undoes or repeats the other; a repeat keeps the first time.
        let read = ok(mark(&item, "read", "2")).await;
        assert_eq!(read["revision"], "3");
        assert_eq!(read["read_status"], "read");
        assert_eq!(read["delivered_at"], received["delivered_at"]);
        assert_eq!(read["processing_status"], "pending");
        assert_eq!(ok(mark(&item, "delivered", "3")).await, read);
        assert_eq!(ok(mark(&item, "read", "3")).await, read);
        assert_eq!(listed(item.clone()).await.unwrap(), read);
        let opened = ok(mark(&second, "read", "1")).await;
        assert_eq!(opened["delivery_status"], "pending");
        assert!(opened.get("delivered_at").is_none());
        let both = ok(mark(&second, "delivered", "2")).await;
        assert_eq!(both["read_at"], opened["read_at"]);
        assert_eq!(both["read_status"], "read");
        assert_eq!(both["revision"], "3");
        let facts: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT e.aggregate_version::bigint, e.aggregate_type, e.payload::text, o.operation_kind
             FROM aw.outbox_events e JOIN aw.operations o
               USING (workspace_id, actor_principal_id, operation_id)
             WHERE e.event_type = 'inbox.changed' AND e.aggregate_id = $1::uuid
               AND e.actor_principal_id = $2::uuid AND e.project_id IS NULL
             ORDER BY e.event_position",
        )
        .bind(&item)
        .bind(&reader.principal)
        .fetch_all(self.admin)
        .await
        .unwrap();
        let fact = |version: i64, kind: &str| {
            let change = r#"{"change": "updated"}"#.to_owned();
            (version, "inbox_item".to_owned(), change, kind.to_owned())
        };
        assert_eq!(
            facts,
            [fact(2, "markInboxDelivered"), fact(3, "markInboxRead")]
        );
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.audit_records WHERE target_type = 'inbox_item'
             AND target_id = $1::uuid AND action = 'inbox.ack' AND result = 'succeeded'",
        )
        .bind(&item)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(audited, 4);

        // An agent marks its own delivery, and so does a viewer.
        let own = ok(with(&agent_token, &agents, "read")).await;
        assert_eq!(own["read_status"], "read");
        self.sql(ROLE, &reader.principal).await;
        let viewed = deliver(&reader.principal, &open, None).await;
        ok(mark(&viewed, "delivered", "1")).await;
        self.sql(
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid",
            &reader.principal,
        )
        .await;

        // Visibility and revision are those under the workspace clock, also on a retry.
        let raced = deliver(&reader.principal, &open, None).await;
        let late = self
            .race(mark(&raced, "read", "1"), Some((HIDE, &open)))
            .await;
        json_error(late, StatusCode::NOT_FOUND, "not_found").await;
        self.conceal(vec![
            ("retry", keyed(&item, "delivered", "1", key)),
            (
                "other request under the key",
                keyed(&item, "read", "1", key),
            ),
        ])
        .await;
        self.sql(SHOW, &open).await;
        assert_eq!(listed(raced.clone()).await.unwrap()["revision"], "1");
        let (left, right) = tokio::join!(
            mark(&raced, "read", "1").send(),
            mark(&raced, "delivered", "1").send()
        );
        let mut statuses = [left.unwrap().status(), right.unwrap().status()];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
        assert_eq!(listed(raced.clone()).await.unwrap()["revision"], "2");

        // A retry does not bring back a source event the inbox no longer names.
        self.sql(
            "DELETE FROM aw.outbox_events WHERE event_id = $1::uuid",
            &event,
        )
        .await;
        assert!(
            listed(item.clone())
                .await
                .unwrap()
                .get("event_id")
                .is_none()
        );
        let mut trimmed = received.clone();
        trimmed.as_object_mut().unwrap().remove("event_id");
        assert_eq!(ok(keyed(&item, "delivered", "1", key)).await, trimmed);
    }

    /// Acknowledging that a required event was processed. Like `inbox_marks`, without a
    /// delivery writer.
    async fn inbox_ack(&self) {
        const HIDE: &str = "UPDATE aw.tasks SET archived_at = now() WHERE task_id = $1::uuid";
        const SHOW: &str = "UPDATE aw.tasks SET archived_at = NULL WHERE task_id = $1::uuid";
        let (owner, reader) = (&self.owner, &self.reader);
        let task = |project: String| async move {
            let request = self.signed(
                owner,
                "/tasks",
                json!({ "project_id": project, "title": "Required", "description": "Inbox",
                    "priority": 0, "acceptance_criteria": ["processed"] }),
            );
            let request = request.header("Idempotency-Key", Uuid::new_v4().to_string());
            let created = json_ok(request.send().await.unwrap(), StatusCode::CREATED).await;
            let task = created["task_id"].as_str().unwrap().to_owned();
            let event: String = sqlx::query_scalar(
                "SELECT event_id::text FROM aw.outbox_events
                 WHERE aggregate_id = $1::uuid AND event_type = 'task.changed'",
            )
            .bind(&task)
            .fetch_one(self.admin)
            .await
            .unwrap();
            (task, event)
        };
        let open = task(self.project(owner, "workspace").await).await;
        let other = task(self.project(owner, "workspace").await).await;
        let closed = task(self.project(owner, "restricted").await).await;
        let event = open.1.as_str();
        let agent = self.agent(reader, None).await;
        let child = self.agent(reader, Some(&agent)).await;
        // `state` is "required", "optional" or "expired".
        let deliver = |recipient: &str, source: &(String, String), state: &'static str| {
            let id = Uuid::new_v4().to_string();
            let insert = sqlx::query(
                "INSERT INTO aw.inbox_items (workspace_id, inbox_item_id, recipient_principal_id,
                     kind, target_type, target_id, event_id, requires_ack, processing_expired_at,
                     dedup_key, created_at)
                 VALUES ($1::uuid, $2::uuid, $3::uuid, 'event', 'task', $4::uuid, $5::uuid,
                     $6 <> 'optional', CASE WHEN $6 = 'expired' THEN now() END, $2, now())",
            )
            .bind(self.workspace.to_owned())
            .bind(id.clone())
            .bind(recipient.to_owned())
            .bind(source.0.clone())
            .bind(source.1.clone())
            .bind(state);
            async move {
                insert.execute(self.admin).await.unwrap();
                id
            }
        };
        let item = deliver(&reader.principal, &open, "required").await;
        let optional = deliver(&reader.principal, &open, "optional").await;
        let expired = deliver(&reader.principal, &open, "expired").await;
        let raced = deliver(&reader.principal, &open, "required").await;
        let late = deliver(&reader.principal, &open, "required").await;
        let hidden = deliver(&reader.principal, &closed, "required").await;
        let foreign = deliver(&owner.principal, &open, "required").await;
        let agents = deliver(&agent, &open, "required").await;
        let childs = deliver(&child, &open, "required").await;
        let unknown = Uuid::new_v4().to_string();

        let token = |principal: &str, scopes: &[&str]| {
            let request = self.signed(
                reader,
                "/credentials",
                json!({ "principal_id": principal, "authority": { "scopes": scopes },
                    "expires_at": self.expires }),
            );
            async move {
                json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["token"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        let all = ["inbox.ack", "inbox.read", "tasks.read", "events.read"];
        let agent_token = token(&agent, &all).await;
        let child_token = token(&child, &all).await;
        let blind = token(
            &reader.principal,
            &["inbox.ack", "tasks.read", "events.read"],
        )
        .await;
        let sourceless = token(&reader.principal, &all[..3]).await;
        let looking = token(&reader.principal, &all[1..]).await;

        let path = |id: &str| format!("/inbox/{id}/ack");
        let body = |revision: &str, event: &str| json!({ "expected_revision": revision, "event_id": event });
        let keyed = |id: &str, revision: &str, event: &str, key: Uuid| {
            self.signed(reader, &path(id), body(revision, event))
                .header("Idempotency-Key", key.to_string())
        };
        let ack =
            |id: &str, revision: &str, event: &str| keyed(id, revision, event, Uuid::new_v4());
        let mark = |id: &str, kind: &str, revision: &str, key: Uuid| {
            self.signed(
                reader,
                &format!("/inbox/{id}/{kind}"),
                json!({ "expected_revision": revision }),
            )
            .header("Idempotency-Key", key.to_string())
        };
        let with = |token: &str, id: &str| {
            self.token(token, &path(id), body("1", event))
                .header("Idempotency-Key", Uuid::new_v4().to_string())
        };
        let ok = |request: reqwest::RequestBuilder| async move {
            json_ok(request.send().await.unwrap(), StatusCode::OK).await
        };
        let listed = |id: String| async move {
            let request = self
                .hub
                .get(&format!(
                    "/v1/workspaces/{}/inbox?limit=200",
                    self.workspace
                ))
                .header("Cookie", &reader.cookie);
            let page = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
            let items = page["items"].as_array().unwrap().clone();
            items
                .into_iter()
                .find(|item| item["inbox_item_id"] == json!(id))
        };
        let stored = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'items', (SELECT jsonb_agg(to_jsonb(i) ORDER BY i.inbox_item_id)
                              FROM aw.inbox_items i),
                    'events', (SELECT count(*) FROM aw.outbox_events),
                    'receipts', (SELECT count(*) FROM aw.operations))",
            )
            .fetch_one(self.admin)
            .await
            .unwrap()
        };

        // Concealment comes before the event, the revision and the state.
        let before = stored().await;
        self.conceal(vec![
            ("unknown", ack(&unknown, "1", event)),
            ("another recipient", ack(&foreign, "1", event)),
            ("own agent", ack(&agents, "1", event)),
            ("hidden source", ack(&hidden, "1", &closed.1)),
            ("hidden source, wrong event", ack(&hidden, "1", event)),
            ("hidden source, stale revision", ack(&hidden, "7", event)),
            ("agent for its owner", with(&agent_token, &item)),
            ("child agent", with(&child_token, &childs)),
            ("no inbox.read", with(&blind, &item)),
            ("no events.read", with(&sourceless, &item)),
        ])
        .await;
        self.refuse(
            StatusCode::FORBIDDEN,
            "permission_denied",
            vec![
                ("no inbox.ack", with(&looking, &item)),
                ("no inbox.ack, unknown item", with(&looking, &unknown)),
            ],
        )
        .await;
        let malformed = [
            json!({}),
            json!(["1", event]),
            json!({ "expected_revision": "1" }),
            json!({ "event_id": event }),
            body("0", event),
            body("1", "event"),
            body("1", &event.to_uppercase()),
            body("1", &event.replace('-', "")),
            json!({ "expected_revision": "1", "event_id": null }),
            json!({ "expected_revision": "1", "event_id": event, "requires_ack": true }),
        ]
        .map(|body| {
            let request = self
                .signed(reader, &path(&item), body)
                .header("Idempotency-Key", Uuid::new_v4().to_string());
            ("body", request)
        });
        self.refuse(StatusCode::BAD_REQUEST, "invalid_request", malformed.into())
            .await;
        self.refuse(
            StatusCode::CONFLICT,
            "revision_conflict",
            vec![
                ("ahead", ack(&item, "2", event)),
                ("ahead, wrong event", ack(&item, "2", &other.1)),
            ],
        )
        .await;
        self.refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_reference",
            vec![
                ("another event", ack(&item, "1", &other.1)),
                ("unknown event", ack(&item, "1", &unknown)),
                ("the item itself", ack(&item, "1", &item)),
                ("expired, another event", ack(&expired, "1", &other.1)),
            ],
        )
        .await;
        self.refuse(
            StatusCode::CONFLICT,
            "invalid_transition",
            vec![
                ("not required", ack(&optional, "1", event)),
                ("expired", ack(&expired, "1", event)),
            ],
        )
        .await;
        assert_eq!(stored().await, before, "a refused ACK changed something");

        // Processing is recorded once, and says nothing about receipt or reading.
        let fresh = listed(item.clone()).await.unwrap();
        assert_eq!(fresh["processing_status"], "pending");
        let key = Uuid::new_v4();
        let first = keyed(&item, "1", event, key).send().await.unwrap();
        assert!(first.headers().get("idempotent-replay").is_none());
        let done = json_ok(first, StatusCode::OK).await;
        let mut expected = fresh.clone();
        expected["revision"] = json!("2");
        expected["processing_status"] = json!("acknowledged");
        expected["acknowledged_at"] = done["acknowledged_at"].clone();
        assert!(done["acknowledged_at"].is_string());
        assert_eq!(done, expected);
        assert_eq!(listed(item.clone()).await.unwrap(), done);
        let after = stored().await;
        let again = keyed(&item, "1", event, key).send().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, StatusCode::OK).await, done);
        self.refuse(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            vec![
                ("another event", keyed(&item, "1", &other.1, key)),
                ("another revision", keyed(&item, "2", event, key)),
                ("another operation", mark(&item, "read", "1", key)),
            ],
        )
        .await;
        self.refuse(
            StatusCode::CONFLICT,
            "revision_conflict",
            vec![("new key, old revision", ack(&item, "1", event))],
        )
        .await;
        assert_eq!(stored().await, after);

        // A repeat keeps the first time; the other marks leave processing alone.
        assert_eq!(ok(ack(&item, "2", event)).await, done);
        let received = ok(mark(&item, "delivered", "2", Uuid::new_v4())).await;
        let read = ok(mark(&item, "read", "3", Uuid::new_v4())).await;
        assert_eq!(received["read_status"], "unread");
        assert_eq!(read["acknowledged_at"], done["acknowledged_at"]);
        assert_eq!(ok(ack(&item, "4", event)).await, read);
        let versions: Vec<i64> = sqlx::query_scalar(
            "SELECT e.aggregate_version::bigint
             FROM aw.outbox_events e JOIN aw.operations o
               USING (workspace_id, actor_principal_id, operation_id)
             WHERE e.event_type = 'inbox.changed' AND e.aggregate_type = 'inbox_item'
               AND e.aggregate_id = $1::uuid AND o.operation_kind = 'ackInboxEvent'",
        )
        .bind(&item)
        .fetch_all(self.admin)
        .await
        .unwrap();
        assert_eq!(versions, [2], "one event for three acknowledgments");

        // An agent acknowledges its own delivery, and so does a viewer.
        let own = ok(with(&agent_token, &agents)).await;
        assert_eq!(own["processing_status"], "acknowledged");
        assert_eq!(own["delivery_status"], "pending");
        self.sql(
            "UPDATE aw.memberships SET role = 'viewer' WHERE principal_id = $1::uuid",
            &reader.principal,
        )
        .await;
        let viewed = deliver(&reader.principal, &open, "required").await;
        ok(ack(&viewed, "1", event)).await;
        self.sql(
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid",
            &reader.principal,
        )
        .await;

        // Visibility, state and revision are those under the workspace clock.
        let hiding = self
            .race(ack(&raced, "1", event), Some((HIDE, &open.0)))
            .await;
        json_error(hiding, StatusCode::NOT_FOUND, "not_found").await;
        self.conceal(vec![
            ("retry", keyed(&item, "1", event, key)),
            (
                "other event under the key",
                keyed(&item, "1", &unknown, key),
            ),
        ])
        .await;
        self.sql(SHOW, &open.0).await;
        let lapsing = self
            .race(
                ack(&late, "1", event),
                Some((
                    "UPDATE aw.inbox_items SET processing_expired_at = now()
                     WHERE inbox_item_id = $1::uuid",
                    &late,
                )),
            )
            .await;
        json_error(lapsing, StatusCode::CONFLICT, "invalid_transition").await;
        let (left, right) = tokio::join!(
            ack(&raced, "1", event).send(),
            ack(&raced, "1", event).send()
        );
        let mut statuses = [left.unwrap().status(), right.unwrap().status()];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
        assert_eq!(listed(raced.clone()).await.unwrap()["revision"], "2");

        // The obligation outlives its event in the outbox. The event ID still binds the
        // ACK, but no answer names it any more.
        let kept = deliver(&reader.principal, &open, "required").await;
        self.sql(
            "DELETE FROM aw.outbox_events WHERE event_id = $1::uuid",
            event,
        )
        .await;
        self.refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_reference",
            vec![("another event, trimmed", ack(&kept, "1", &other.1))],
        )
        .await;
        let settled = ok(ack(&kept, "1", event)).await;
        assert_eq!(settled["processing_status"], "acknowledged");
        assert!(settled.get("event_id").is_none());
        assert_eq!(listed(kept.clone()).await.unwrap(), settled);
        let mut trimmed = done.clone();
        trimmed.as_object_mut().unwrap().remove("event_id");
        assert_eq!(ok(keyed(&item, "1", event, key)).await, trimmed);
    }

    /// Creating and ending own subscriptions, both judged by `listSubscriptions`.
    async fn subscriptions(&self) {
        const HIDE: &str = "UPDATE aw.tasks SET archived_at = now() WHERE task_id = $1::uuid";
        const SHOW: &str = "UPDATE aw.tasks SET archived_at = NULL WHERE task_id = $1::uuid";
        const SCOPED: &str = "UPDATE aw.tasks SET task_scope = '{\"restricted\":true}'
            WHERE task_id = $1::uuid";
        const VIEWER: &str =
            "UPDATE aw.memberships SET role = 'viewer' WHERE principal_id = $1::uuid";
        const MEMBER: &str =
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid";
        const REMOVE: &str = "UPDATE aw.memberships SET removed_at = clock_timestamp()
            WHERE principal_id = $1::uuid";
        const REJOIN: &str =
            "UPDATE aw.memberships SET removed_at = NULL WHERE principal_id = $1::uuid";
        let (owner, reader) = (&self.owner, &self.reader);
        let new = Uuid::new_v4;
        let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
        let task = |project: String| async move {
            let request = self.signed(
                owner,
                "/tasks",
                json!({ "project_id": project, "title": "Followed", "description": "Events",
                    "priority": 0, "acceptance_criteria": ["followed"] }),
            );
            let request = request.header("Idempotency-Key", Uuid::new_v4().to_string());
            json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["task_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let project = self.project(owner, "workspace").await;
        let closed_project = self.project(owner, "restricted").await;
        let open = task(project.clone()).await;
        let other = task(project.clone()).await;
        let archived = task(project.clone()).await;
        let scoped = task(project.clone()).await;
        let closed = task(closed_project.clone()).await;
        self.sql(HIDE, &archived).await;
        self.sql(SCOPED, &scoped).await;
        let agent = self.agent(reader, None).await;
        let child = self.agent(reader, Some(&agent)).await;
        let group = json!({ "name": "Followers", "member_principal_ids": [reader.principal] });
        let group = self.group(owner, new(), &group).send().await.unwrap();
        let group = json_ok(group, StatusCode::CREATED).await["group_id"].clone();
        let group = group.as_str().unwrap();

        let token = |principal: &str, scopes: &[&str]| {
            let request = self.signed(
                reader,
                "/credentials",
                json!({ "principal_id": principal, "authority": { "scopes": scopes },
                    "expires_at": self.expires }),
            );
            async move {
                json_ok(request.send().await.unwrap(), StatusCode::CREATED).await["token"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        let all = ["subscriptions.manage", "events.read", "tasks.read"];
        let agent_token = token(&agent, &all).await;
        let child_token = token(&child, &all).await;
        let blind = token(&reader.principal, &["subscriptions.manage", "tasks.read"]).await;
        let looking = token(&reader.principal, &["events.read", "tasks.read"]).await;

        let target = |kind: &str, id: &str| json!({ "kind": kind, "id": id });
        let to = |targets: Value| json!({ "targets": targets, "event_types": ["task.changed"] });
        let keyed = |body: &Value, key: Uuid| {
            self.signed(reader, "/subscriptions", body.clone())
                .header("Idempotency-Key", key.to_string())
        };
        let ask = |body: Value| keyed(&body, new());
        let with = |token: &str, body: Value| {
            self.token(token, "/subscriptions", body)
                .header("Idempotency-Key", new().to_string())
        };
        let created = |request: reqwest::RequestBuilder| async move {
            json_ok(request.send().await.unwrap(), StatusCode::CREATED).await
        };
        let id_of = |made: &Value| made["subscription_id"].as_str().unwrap().to_owned();
        let list = |request: reqwest::RequestBuilder| async move {
            let page = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
            page["items"].as_array().unwrap().clone()
        };
        let url = format!("/v1/workspaces/{}/subscriptions?limit=200", self.workspace);
        let listed = |id: String| {
            let request = self.hub.get(&url).header("Cookie", &reader.cookie);
            async move {
                let items = list(request).await;
                items
                    .into_iter()
                    .find(|item| item["subscription_id"] == json!(id))
            }
        };
        let stored = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT jsonb_build_object(
                    'subscriptions', (SELECT jsonb_agg(to_jsonb(s) ORDER BY s.subscription_id)
                                      FROM aw.subscriptions s),
                    'targets', (SELECT count(*) FROM aw.subscription_targets),
                    'types', (SELECT count(*) FROM aw.subscription_event_types),
                    'objects', (SELECT count(*) FROM aw.workspace_objects),
                    'audit', (SELECT count(*) FROM aw.audit_records),
                    'events', (SELECT count(*) FROM aw.outbox_events),
                    'receipts', (SELECT count(*) FROM aw.operations))",
            )
            .fetch_one(self.admin)
            .await
            .unwrap()
        };

        // Whatever the list would leave out is refused, and always in the same way.
        let before = stored().await;
        let unknown = new().to_string();
        let mut refused = Vec::new();
        for (label, targets) in [
            ("unknown task", json!([target("task", &unknown)])),
            ("unknown project", json!([target("project", &unknown)])),
            ("another workspace", json!([target("workspace", &unknown)])),
            ("hidden task", json!([target("task", &closed)])),
            (
                "hidden project",
                json!([target("project", &closed_project)]),
            ),
            ("archived task", json!([target("task", &archived)])),
            ("task with a scope", json!([target("task", &scoped)])),
            ("wrong kind", json!([target("project", &open)])),
            ("kind the list omits", json!([target("group", group)])),
            ("no such kind", json!([target("task\0", &open)])),
            (
                "one hidden among readable",
                json!([target("task", &open), target("task", &closed)]),
            ),
            (
                "project of another task",
                json!([{ "kind": "task", "id": open, "project_id": closed_project }]),
            ),
            (
                "unknown project of a task",
                json!([{ "kind": "task", "id": open, "project_id": unknown }]),
            ),
            (
                "project of a workspace",
                json!([{ "kind": "workspace", "id": self.workspace, "project_id": project }]),
            ),
            (
                "revision not reached",
                json!([{ "kind": "task", "id": open, "revision": "99" }]),
            ),
            (
                "hidden, revision not reached",
                json!([{ "kind": "task", "id": closed, "revision": "99" }]),
            ),
        ] {
            refused.push((label, ask(to(targets))));
        }
        // The ceiling of a bearer hides what its human can read.
        refused.push((
            "no projects.read",
            with(&agent_token, to(json!([target("project", &project)]))),
        ));
        refused.push((
            "no workspace.read",
            with(
                &agent_token,
                to(json!([target("workspace", self.workspace)])),
            ),
        ));
        self.refuse(unprocessable, "invalid_reference", refused)
            .await;
        let mut denied = Vec::new();
        for (label, token) in [
            ("no subscriptions.manage", &looking),
            ("no events.read", &blind),
            ("child agent", &child_token),
        ] {
            denied.push((label, with(token, to(json!([target("task", &open)])))));
            denied.push((label, with(token, to(json!([target("task", &unknown)])))));
            denied.push((label, with(token, to(json!([])))));
        }
        self.refuse(StatusCode::FORBIDDEN, "permission_denied", denied)
            .await;
        let types = |count: usize| (0..count).map(|n| format!("type.{n}")).collect::<Vec<_>>();
        let many: Vec<Value> = (0..101)
            .map(|_| target("task", &new().to_string()))
            .collect();
        let mut malformed = Vec::new();
        for body in [
            json!({}),
            json!([[], []]),
            json!({ "targets": [] }),
            json!({ "event_types": ["task.changed"] }),
            json!({ "targets": [], "event_types": [] }),
            json!({ "targets": [], "event_types": [], "event_scope": "selected" }),
            json!({ "targets": [], "event_types": ["task.changed"], "event_scope": null }),
            json!({ "targets": [], "event_types": ["task.changed"], "event_scope": "all" }),
            json!({ "targets": [], "event_types": ["task.changed", "task.changed"] }),
            json!({ "targets": [], "event_types": ["Task"] }),
            json!({ "targets": [], "event_types": [""] }),
            json!({ "targets": [], "event_types": ["t".repeat(101)] }),
            json!({ "targets": [], "event_types": types(101) }),
            json!({ "targets": [], "event_types": ["task.changed"], "path": "src" }),
            to(json!(many)),
            to(json!([target("task", &open), target("task", &open)])),
            to(json!([["task", open]])),
            to(json!([{ "kind": "task" }])),
            to(json!([target("task", &open.to_uppercase())])),
            to(json!([{ "kind": "task", "id": open, "path_filter": {} }])),
            to(json!([{ "kind": "task", "id": open, "project_id": null }])),
            to(json!([{ "kind": "task", "id": open, "revision": "0" }])),
            to(json!([{ "kind": "task", "id": open, "revision": 1 }])),
        ] {
            malformed.push(("body", ask(body)));
        }
        self.refuse(StatusCode::BAD_REQUEST, "invalid_request", malformed)
            .await;
        json_error(
            self.signed(reader, "/subscriptions", to(json!([target("task", &open)])))
                .send()
                .await
                .unwrap(),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;
        assert_eq!(stored().await, before, "a refusal changed something");

        // The answer is what the list shows, for each kind it can show.
        let epoch = self.epoch().await;
        let mut body = to(json!([
            { "kind": "workspace", "id": self.workspace },
            { "kind": "task", "id": open, "project_id": project, "revision": "1" },
            { "kind": "project", "id": project },
        ]));
        body["event_types"] = json!(["task.ready", "message.created"]);
        let key = new();
        let first = keyed(&body, key).send().await.unwrap();
        assert!(first.headers().get("idempotent-replay").is_none());
        let made = json_ok(first, StatusCode::CREATED).await;
        let id = id_of(&made);
        assert_eq!(
            made,
            json!({ "subscription_id": id, "revision": "1", "event_scope": "selected",
                "event_types": ["message.created", "task.ready"],
                "targets": [
                    { "kind": "project", "id": project },
                    { "kind": "task", "id": open, "project_id": project, "revision": "1" },
                    { "kind": "workspace", "id": self.workspace },
                ] })
        );
        assert_eq!(listed(id.clone()).await.unwrap(), made);
        let after = stored().await;
        let again = keyed(&body, key).send().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, StatusCode::CREATED).await, made);
        // The selections are sets, so their order does not make another request.
        let mut reordered = body.clone();
        for set in ["targets", "event_types"] {
            reordered[set].as_array_mut().unwrap().reverse();
        }
        assert_ne!(reordered, body);
        let again = keyed(&reordered, key).send().await.unwrap();
        assert_eq!(again.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(again, StatusCode::CREATED).await, made);
        for changed in [
            to(json!([target("task", &open)])),
            to(json!([target("task", &closed)])),
        ] {
            let reused = keyed(&changed, key).send().await.unwrap();
            json_error(reused, StatusCode::CONFLICT, "idempotency_conflict").await;
        }
        assert_eq!(stored().await, after);
        let wide = json!({ "targets": [], "event_types": [], "event_scope": "all_authorized" });
        let wide = created(ask(wide)).await;
        assert_eq!(wide["event_scope"], "all_authorized");
        assert_eq!(listed(id_of(&wide)).await.unwrap(), wide);
        let full = json!({ "targets": [], "event_types": types(100) });
        let full = created(ask(full)).await;
        assert_eq!(listed(id_of(&full)).await.unwrap(), full);

        // Everyone has their own: an agent, its human and the owner see no other.
        let agents = created(with(&agent_token, to(json!([target("task", &open)])))).await;
        assert_eq!(
            list(self.hub.get(&url).bearer_auth(&agent_token)).await,
            std::slice::from_ref(&agents)
        );
        assert!(listed(id_of(&agents)).await.is_none());
        let owned = self
            .signed(
                owner,
                "/subscriptions",
                to(json!([target("task", &closed)])),
            )
            .header("Idempotency-Key", new().to_string());
        let owned = created(owned).await;
        assert!(listed(id_of(&owned)).await.is_none());
        self.sql(VIEWER, &reader.principal).await;
        let viewed = created(ask(to(json!([target("task", &open)])))).await;
        assert_eq!(listed(id_of(&viewed)).await.unwrap(), viewed);
        self.sql(MEMBER, &reader.principal).await;

        // Access is that under the workspace clock, also on a retry.
        let raced = to(json!([target("task", &other)]));
        let raced_key = new();
        let before = stored().await;
        let late = self
            .race(keyed(&raced, raced_key), Some((HIDE, &other)))
            .await;
        json_error(late, unprocessable, "invalid_reference").await;
        assert_eq!(stored().await, before);
        self.sql(SHOW, &other).await;
        let late = self
            .race(keyed(&raced, raced_key), Some((REMOVE, &reader.principal)))
            .await;
        assert!(late.status().is_client_error(), "{}", late.status());
        self.sql(REJOIN, &reader.principal).await;
        assert_eq!(stored().await, before);
        let followed = created(keyed(&raced, raced_key)).await;
        let followed_id = id_of(&followed);
        self.sql(HIDE, &other).await;
        let retried = keyed(&raced, raced_key).send().await.unwrap();
        json_error(retried, unprocessable, "invalid_reference").await;
        assert!(listed(followed_id.clone()).await.is_none());

        // Ending goes by ownership: only the caller's own live subscription is there.
        let end = |id: &str| format!("/subscriptions/{id}/revoke");
        let why = |revision: &str| json!({ "expected_revision": revision, "reason": "done" });
        let ending = |id: &str, revision: &str, key: Uuid| {
            self.signed(reader, &end(id), why(revision))
                .header("Idempotency-Key", key.to_string())
        };
        let end_with = |token: &str, id: &str| {
            self.token(token, &end(id), why("1"))
                .header("Idempotency-Key", new().to_string())
        };
        let before = stored().await;
        self.conceal(vec![
            ("unknown", ending(&unknown, "1", new())),
            ("own agent's", ending(&id_of(&agents), "1", new())),
            ("another member's", ending(&id_of(&owned), "1", new())),
            ("agent for its human", end_with(&agent_token, &id)),
            ("child agent", end_with(&child_token, &id)),
        ])
        .await;
        self.refuse(
            StatusCode::FORBIDDEN,
            "permission_denied",
            vec![
                ("own", end_with(&looking, &id)),
                ("unknown", end_with(&looking, &unknown)),
            ],
        )
        .await;
        let mut malformed = Vec::new();
        for body in [
            json!({ "expected_revision": "1" }),
            json!({ "reason": "done" }),
            json!({ "expected_revision": "0", "reason": "done" }),
            json!({ "expected_revision": "1", "reason": "" }),
            json!({ "expected_revision": "1", "reason": "r".repeat(1001) }),
            json!({ "expected_revision": "1", "reason": "done", "ended_at": null }),
        ] {
            let request = self.signed(reader, &end(&id), body);
            malformed.push(("body", request.header("Idempotency-Key", new().to_string())));
        }
        self.refuse(StatusCode::BAD_REQUEST, "invalid_request", malformed)
            .await;
        for id in [&id, &followed_id] {
            let stale = ending(id, "2", new()).send().await.unwrap();
            json_error(stale, StatusCode::CONFLICT, "revision_conflict").await;
        }
        assert_eq!(stored().await, before, "a refusal changed something");

        let gone = |response: Response, replayed: bool| async move {
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(response.headers()["x-aw-version"], "1.0");
            assert!(response.headers().contains_key("x-request-id"));
            assert_eq!(
                response.headers().contains_key("idempotent-replay"),
                replayed
            );
            assert!(response.bytes().await.unwrap().is_empty());
        };
        let end_key = new();
        gone(ending(&id, "1", end_key).send().await.unwrap(), false).await;
        assert!(listed(id.clone()).await.is_none());
        let ended = stored().await;
        gone(ending(&id, "1", end_key).send().await.unwrap(), true).await;
        let reused = ending(&id, "2", end_key).send().await.unwrap();
        json_error(reused, StatusCode::CONFLICT, "idempotency_conflict").await;
        self.conceal(vec![
            ("ended", ending(&id, "1", new())),
            ("ended, current revision", ending(&id, "2", new())),
        ])
        .await;
        // The first answer to `subscribe` stays the answer to its key; it revives nothing.
        assert_eq!(created(keyed(&body, key)).await, made);
        assert!(listed(id.clone()).await.is_none());
        assert_eq!(stored().await, ended);
        self.sql(HIDE, &open).await;
        gone(ending(&id, "1", end_key).send().await.unwrap(), true).await;
        self.sql(SHOW, &open).await;

        // A lost target hides the subscription, and its owner can still leave it.
        self.sql(SHOW, &other).await;
        assert_eq!(listed(followed_id.clone()).await.unwrap(), followed);
        self.sql(HIDE, &other).await;
        assert!(listed(followed_id.clone()).await.is_none());
        let left_key = new();
        let left = ending(&followed_id, "1", left_key).send().await.unwrap();
        gone(left, false).await;
        let left = ending(&followed_id, "1", left_key).send().await.unwrap();
        gone(left, true).await;
        self.conceal(vec![("ended, hidden", ending(&followed_id, "2", new()))])
            .await;
        self.sql(SHOW, &other).await;
        assert!(listed(followed_id.clone()).await.is_none());
        let wide_id = id_of(&wide);
        gone(end_with(&blind, &wide_id).send().await.unwrap(), false).await;
        assert!(listed(wide_id).await.is_none());

        // The caller's own authority is that under the workspace clock.
        let viewed_id = id_of(&viewed);
        let before = stored().await;
        let late = self
            .race(
                ending(&viewed_id, "1", new()),
                Some((REMOVE, &reader.principal)),
            )
            .await;
        assert!(late.status().is_client_error(), "{}", late.status());
        self.sql(REJOIN, &reader.principal).await;
        assert_eq!(stored().await, before);
        let (left, right) = tokio::join!(
            ending(&viewed_id, "1", new()).send(),
            ending(&viewed_id, "1", new()).send()
        );
        let mut statuses = [left.unwrap().status(), right.unwrap().status()];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND]);
        gone(
            end_with(&agent_token, &id_of(&agents))
                .send()
                .await
                .unwrap(),
            false,
        )
        .await;

        // One fact and one audit record each. Nobody else's cursors end.
        let facts: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT e.aggregate_version::bigint, e.payload->>'change', o.operation_kind
             FROM aw.outbox_events e JOIN aw.operations o
               USING (workspace_id, actor_principal_id, operation_id)
             JOIN aw.audit_records a USING (workspace_id, actor_principal_id, operation_id)
             WHERE e.event_type = 'subscription.changed' AND e.aggregate_type = 'subscription'
               AND e.aggregate_id = $1::uuid AND e.project_id IS NULL
               AND a.target_id = e.aggregate_id AND a.action = 'subscriptions.manage'
               AND a.result = 'succeeded'
             ORDER BY e.event_position",
        )
        .bind(&id)
        .fetch_all(self.admin)
        .await
        .unwrap();
        let fact = |version, change: &str, kind: &str| (version, change.into(), kind.into());
        assert_eq!(
            facts,
            [
                fact(1, "created", "subscribe"),
                fact(2, "removed", "unsubscribe")
            ]
        );
        assert_eq!(self.epoch().await, epoch);

        // No earlier write registers a workspace as something to refer to.
        let fresh = self
            .hub
            .post("/v1/workspaces")
            .header("Origin", ORIGIN)
            .header("Cookie", &owner.cookie)
            .header("X-AW-CSRF", &owner.csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "name": "Followed" }));
        let fresh = json_ok(fresh.send().await.unwrap(), StatusCode::CREATED).await;
        let fresh = fresh["workspace_id"].as_str().unwrap();
        let path = format!("/v1/workspaces/{fresh}/subscriptions");
        let mut made = Vec::new();
        for _ in 0..2 {
            let request = self
                .hub
                .post(&path)
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .header("Idempotency-Key", new().to_string())
                .json(&to(json!([target("workspace", fresh)])));
            made.push(created(request).await);
        }
        made.sort_by_key(|item| id_of(item));
        let shown = list(self.hub.get(&path).header("Cookie", &owner.cookie)).await;
        assert_eq!(shown, made);
    }

    /// Requests sent in turn, each waiting for a database lock, while `lock` is held.
    /// `change` then commits first.
    async fn stalled(
        &self,
        lock: &'static str,
        change: Option<&'static str>,
        id: &str,
        requests: Vec<reqwest::RequestBuilder>,
    ) -> Vec<Response> {
        let mut holding = self.admin.begin().await.unwrap();
        if lock.contains("$1") {
            sqlx::query(lock).bind(id).execute(&mut *holding).await
        } else {
            sqlx::query(lock).execute(&mut *holding).await
        }
        .unwrap();
        let mut sent = Vec::new();
        for request in requests {
            sent.push(tokio::spawn(request.send()));
            timeout(Duration::from_secs(20), async {
                while sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM pg_stat_activity
                        WHERE usename = $1 AND wait_event_type = 'Lock'",
                )
                .bind(self.runtime_role)
                .fetch_one(self.admin)
                .await
                .unwrap()
                    < sent.len() as i64
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("every request waits for a lock");
        }
        if let Some(change) = change {
            let done = sqlx::query(change).bind(id).execute(&mut *holding).await;
            assert_eq!(done.unwrap().rows_affected(), 1);
        }
        holding.commit().await.unwrap();
        let mut answers = Vec::new();
        for request in sent {
            answers.push(request.await.unwrap().unwrap());
        }
        answers
    }

    /// One workspace per account and key, and a receipt that only this account reads.
    async fn workspace_receipts(&self, password: &str) {
        const ACCOUNT: &str = "SELECT 1 FROM aw.human_users WHERE user_id = (SELECT user_id
            FROM aw.principals WHERE principal_id = $1::uuid) FOR UPDATE";
        const CLOCK: &str =
            "SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1::uuid FOR UPDATE";
        const REMOVE: &str = "UPDATE aw.memberships SET removed_at = clock_timestamp()
            WHERE workspace_id = $1::uuid";
        const REJOIN: &str =
            "UPDATE aw.memberships SET removed_at = NULL WHERE workspace_id = $1::uuid";
        const EXPIRE: &str = "UPDATE aw.workspace_creation_operations
            SET completed_at = completed_at - interval '30 days',
                result_expires_at = clock_timestamp() WHERE workspace_id = $1::uuid";
        const COMPACT: &str = "UPDATE aw.workspace_creation_operations
            SET response_status = NULL, response_body = NULL, compacted_at = clock_timestamp()
            WHERE workspace_id = $1::uuid";
        let (owner, reader) = (&self.owner, &self.reader);
        let new = || Uuid::new_v4().to_string();
        let sign = |who: &Person, body: Value| {
            self.hub
                .post("/v1/workspaces")
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .json(&body)
        };
        let create = |who: &Person, key: &str, name: &str| {
            sign(who, json!({ "name": name })).header("Idempotency-Key", key)
        };
        let receipt = |who: &Person, key: &str| {
            self.hub
                .get(&format!("/v1/workspace-creation-operations/{key}"))
                .header("Cookie", &who.cookie)
        };
        let count = || async {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT (SELECT count(*) FROM aw.workspaces),
                        (SELECT count(*) FROM aw.workspace_creation_operations)",
            )
            .fetch_one(self.admin)
            .await
            .unwrap()
        };
        let refused = |request: reqwest::RequestBuilder, status: u16, code: &'static str| async move {
            let response = request.send().await.unwrap();
            let status = StatusCode::from_u16(status).unwrap();
            let mut body = json_error(response, status, code).await;
            body["error"]["request_id"] = Value::Null;
            body
        };
        // The workspace, and whether the answer was a replay.
        let made = |response: Response| async move {
            let replay = response.headers().get("idempotent-replay").cloned();
            assert!(replay.as_ref().is_none_or(|value| value == "true"));
            (
                json_ok(response, StatusCode::CREATED).await,
                replay.is_some(),
            )
        };

        // Nothing is created without a canonical key, a well-formed body and a browser.
        let before = count().await;
        let key = new();
        let named = json!({ "name": "Kept" });
        refused(sign(owner, named.clone()), 412, "precondition_required").await;
        refused(
            create(owner, &key.to_uppercase(), "Kept"),
            400,
            "invalid_request",
        )
        .await;
        for body in [
            json!({ "name": "" }),
            json!({}),
            json!({ "name": "Kept", "role": "owner" }),
        ] {
            let request = sign(owner, body).header("Idempotency-Key", &key);
            refused(request, 400, "invalid_request").await;
        }
        let bearer = self
            .bearer(owner, &owner.principal, "workspace.manage")
            .await;
        let bearer = bearer["token"].as_str().unwrap();
        let request = self.hub.post("/v1/workspaces").bearer_auth(bearer);
        let request = request.header("Idempotency-Key", &key).json(&named);
        refused(request, 403, "permission_denied").await;
        let path = format!("/v1/workspace-creation-operations/{key}");
        let request = self.hub.get(&path).bearer_auth(bearer);
        refused(request, 403, "permission_denied").await;
        refused(self.hub.get(&path), 401, "authentication_required").await;
        let request = receipt(owner, &key.to_uppercase());
        refused(request, 400, "invalid_request").await;
        let unknown = refused(receipt(owner, &key), 404, "not_found").await;
        assert_eq!(count().await, before);

        // The receipt names what was created. A retry returns the first answer.
        let first = create(owner, &key, "Kept").send().await.unwrap();
        let (workspace, replay) = made(first).await;
        assert!(!replay);
        let id = workspace["workspace_id"].as_str().unwrap();
        let committed = json!({
            "operation_id": key,
            "operation_type": "createWorkspace",
            "status": "committed",
            "created_at": workspace["created_at"],
            "target": { "kind": "workspace", "id": id, "revision": "1" },
        });
        let read = |request: reqwest::RequestBuilder| async move {
            json_ok(request.send().await.unwrap(), StatusCode::OK).await
        };
        assert_eq!(read(receipt(owner, &key)).await, committed);
        let again = create(owner, &key, "Kept").send().await.unwrap();
        assert_eq!(made(again).await, (workspace.clone(), true));
        refused(create(owner, &key, "Other"), 409, "idempotency_conflict").await;
        let one = (before.0 + 1, before.1 + 1);
        assert_eq!(count().await, one);

        // Another account learns nothing, and the key is free for its own workspace.
        let foreign = refused(receipt(reader, &key), 404, "not_found").await;
        assert_eq!(foreign, unknown);
        let theirs = create(reader, &key, "Theirs").send().await.unwrap();
        let (theirs, replay) = made(theirs).await;
        assert!(!replay && theirs["workspace_id"] != workspace["workspace_id"]);
        assert_eq!(
            read(receipt(reader, &key)).await["target"]["id"],
            theirs["workspace_id"]
        );
        assert_eq!(read(receipt(owner, &key)).await, committed);

        // After a lost response, a new session of the account finds the outcome.
        let login = self
            .hub
            .post("/v1/auth/login")
            .header("Origin", ORIGIN)
            .json(&json!({ "email": "owner@example.test", "password": password }))
            .send()
            .await
            .unwrap();
        let cookie = cookie_from(&login);
        let identity = json_ok(login, StatusCode::OK).await;
        let later = Person {
            cookie,
            csrf: identity["csrf_token"].as_str().unwrap().to_owned(),
            principal: owner.principal.clone(),
        };
        assert_eq!(read(receipt(&later, &key)).await, committed);
        let again = create(&later, &key, "Kept").send().await.unwrap();
        assert_eq!(made(again).await, (workspace.clone(), true));

        // Two sessions race with one key: one creates and the other replays.
        let (before, raced) = (count().await, new());
        let both = vec![
            create(owner, &raced, "Raced key"),
            create(&later, &raced, "Raced key"),
        ];
        let mut answers = Vec::new();
        for response in self.stalled(ACCOUNT, None, &owner.principal, both).await {
            answers.push(made(response).await);
        }
        assert_eq!(answers[0].0, answers[1].0);
        assert_ne!(answers[0].1, answers[1].1);
        assert_eq!(count().await, (before.0 + 1, before.1 + 1));

        // A read during the creation waits for its outcome instead of missing it.
        let slow = new();
        let both = vec![create(owner, &slow, "Slow"), receipt(&later, &slow)];
        let mut answers = self
            .stalled(
                "LOCK TABLE aw.workspace_creation_operations IN SHARE MODE",
                None,
                "",
                both,
            )
            .await;
        let found = json_ok(answers.pop().unwrap(), StatusCode::OK).await;
        let (created, _) = made(answers.pop().unwrap()).await;
        assert_eq!(found["status"], "committed");
        assert_eq!(found["target"]["id"], created["workspace_id"]);

        // Who lost the workspace is refused before the key, the body or the age counts.
        let both = vec![receipt(owner, &key)];
        let mut answers = self.stalled(CLOCK, Some(REMOVE), id, both).await;
        json_error(answers.pop().unwrap(), StatusCode::NOT_FOUND, "not_found").await;
        assert_eq!(
            refused(receipt(owner, &key), 404, "not_found").await,
            unknown
        );
        let before = count().await;
        for name in ["Kept", "Other"] {
            refused(create(owner, &key, name), 403, "permission_denied").await;
        }
        self.sql(REJOIN, id).await;
        self.sql(
            "UPDATE aw.workspaces SET archived_at = clock_timestamp() WHERE workspace_id = $1::uuid",
            id,
        )
        .await;
        assert_eq!(
            refused(receipt(owner, &key), 404, "not_found").await,
            unknown
        );
        refused(create(owner, &key, "Kept"), 403, "permission_denied").await;
        self.sql(
            "UPDATE aw.workspaces SET archived_at = NULL WHERE workspace_id = $1::uuid",
            id,
        )
        .await;
        assert_eq!(read(receipt(owner, &key)).await, committed);

        // An expired or compacted receipt still holds its key and never runs again.
        for age in [EXPIRE, COMPACT] {
            self.sql(age, id).await;
            refused(receipt(owner, &key), 410, "idempotency_expired").await;
            refused(create(owner, &key, "Kept"), 410, "idempotency_expired").await;
            refused(create(owner, &key, "Other"), 409, "idempotency_conflict").await;
        }
        assert_eq!(count().await, before);

        // A replay needs a session that is still open.
        let out = self
            .hub
            .post("/v1/auth/logout")
            .header("Origin", ORIGIN)
            .header("Cookie", &later.cookie)
            .header("X-AW-CSRF", &later.csrf);
        assert!(out.send().await.unwrap().status().is_success());
        refused(receipt(&later, &raced), 401, "invalid_credential").await;
        refused(
            create(&later, &raced, "Raced key"),
            401,
            "invalid_credential",
        )
        .await;
        read(receipt(owner, &raced)).await;
    }

    /// Create and revoke service principals: authority ceilings, caller gates,
    /// idempotent receipts, optimistic concurrency, cross-workspace concealment,
    /// and atomic revocation of dependent tokens, project grants, and subscriptions.
    async fn service_principals(&self, other_workspace: &str) {
        const ADMIN: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        const OWNER: &str =
            "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";

        let (owner, steward, reader) = (&self.owner, &self.steward, &self.reader);
        // `rechecks` promotes `steward` to `owner` and leaves that role in place.
        self.sql(ADMIN, &steward.principal).await;
        let workspace = Uuid::parse_str(self.workspace).unwrap();
        let new = Uuid::new_v4;
        let create = |who: &Person, ws: &str, key: Uuid, body: Value| {
            self.hub
                .post(&format!("/v1/workspaces/{ws}/service-principals"))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let revoke = |who: &Person, ws: &str, principal: &str, key: Uuid, body: Value| {
            self.hub
                .post(&format!(
                    "/v1/workspaces/{ws}/service-principals/{principal}/revoke"
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let sp_count = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM aw.service_principals WHERE workspace_id = $1",
            )
            .bind(workspace)
            .fetch_one(self.admin)
            .await
            .unwrap()
        };

        let before_count = sp_count().await;

        // 1. Happy path creation with explicitly scoped service authority.
        let create_key = new();
        let scopes = json!(["tasks.read", "git.report", "integrations.report"]);
        let create_body = json!({
            "name": "ci-reporter",
            "authority": { "scopes": scopes },
        });
        let created_resp = create(owner, self.workspace, create_key, create_body.clone())
            .send()
            .await
            .unwrap();
        assert!(created_resp.headers().get("idempotent-replay").is_none());
        let created = json_ok(created_resp, StatusCode::CREATED).await;
        let obj = created.as_object().unwrap();
        assert_eq!(obj.len(), 5);
        let service_id = created["principal_id"].as_str().unwrap().to_owned();
        let service_uuid = Uuid::parse_str(&service_id).unwrap();
        assert_eq!(created["name"], "ci-reporter");
        assert_eq!(created["revision"], "1");
        assert_eq!(created["status"], "active");
        assert_eq!(created["authority"], json!({ "scopes": scopes }));
        assert_eq!(sp_count().await, before_count + 1);

        // Persisted cleanly in both `aw.principals` and `aw.service_principals`.
        let persisted: (String, bool, bool, bool, String, Value, i64) = sqlx::query_as(
            "SELECT p.kind, p.user_id IS NULL, p.owner_principal_id IS NULL,
                    p.disabled_at IS NULL, sp.name, sp.permission_ceiling, sp.revision::bigint
             FROM aw.principals p
             JOIN aw.service_principals sp
               ON sp.workspace_id = p.workspace_id AND sp.principal_id = p.principal_id
             WHERE p.workspace_id = $1 AND p.principal_id = $2",
        )
        .bind(workspace)
        .bind(service_uuid)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(
            persisted,
            (
                "service".to_owned(),
                true,
                true,
                true,
                "ci-reporter".to_owned(),
                json!({ "scopes": scopes }),
                1
            )
        );

        // Receipt, audit, and outbox event recorded atomically.
        let op_resp = self
            .hub
            .get(&format!(
                "/v1/workspaces/{}/operations/{create_key}",
                self.workspace
            ))
            .header("Cookie", &owner.cookie)
            .send()
            .await
            .unwrap();
        let op = json_ok(op_resp, StatusCode::OK).await;
        assert_eq!(op["operation_type"], "createServicePrincipal");
        assert_eq!(op["status"], "committed");
        let created_trail: (String, Value, String, String) = sqlx::query_as(
            "SELECT e.event_type, e.payload, a.action, a.result
             FROM aw.outbox_events e
             JOIN aw.audit_records a
               ON a.workspace_id = e.workspace_id AND a.operation_id = e.operation_id
             WHERE e.workspace_id = $1 AND e.operation_id = $2",
        )
        .bind(workspace)
        .bind(create_key)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(
            created_trail,
            (
                "credential.changed".to_owned(),
                json!({ "change": "created" }),
                "credentials.manage".to_owned(),
                "succeeded".to_owned()
            )
        );

        // 2. Idempotency replay, key conflict, and missing Idempotency-Key.
        let replayed_resp = create(owner, self.workspace, create_key, create_body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            replayed_resp
                .headers()
                .get("idempotent-replay")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        let replayed = json_ok(replayed_resp, StatusCode::CREATED).await;
        assert_eq!(replayed, created);
        assert_eq!(sp_count().await, before_count + 1);

        let conflict_resp = create(
            owner,
            self.workspace,
            create_key,
            json!({ "name": "other-name", "authority": { "scopes": ["tasks.read"] } }),
        )
        .send()
        .await
        .unwrap();
        json_error(conflict_resp, StatusCode::CONFLICT, "idempotency_conflict").await;

        let missing_key_resp = self
            .hub
            .post(&format!(
                "/v1/workspaces/{}/service-principals",
                self.workspace
            ))
            .header("Origin", ORIGIN)
            .header("Cookie", &owner.cookie)
            .header("X-AW-CSRF", &owner.csrf)
            .json(&json!({ "name": "no-key", "authority": { "scopes": [] } }))
            .send()
            .await
            .unwrap();
        json_error(
            missing_key_resp,
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;

        // 3. Empty scopes is valid (zero authority).
        let empty_resp = create(
            owner,
            self.workspace,
            new(),
            json!({ "name": "idle-service", "authority": { "scopes": [] } }),
        )
        .send()
        .await
        .unwrap();
        let second = json_ok(empty_resp, StatusCode::CREATED).await;
        let second_id = second["principal_id"].as_str().unwrap().to_owned();
        assert_eq!(second["authority"], json!({ "scopes": [] }));
        assert_eq!(sp_count().await, before_count + 2);

        // 4. Malformed / unsupported authority and request fields return 400.
        let some_id = Uuid::new_v4().to_string();
        for bad_body in [
            json!({ "name": "", "authority": { "scopes": [] } }),
            json!({ "name": "x", "authority": { "scopes": ["tasks.read"], "project_ids": [some_id] } }),
            json!({ "name": "x", "authority": { "scopes": ["tasks.read"], "task_ids": [some_id] } }),
            json!({ "name": "x", "authority": { "scopes": ["tasks.read"], "resource_prefixes": ["src/"] } }),
            json!({ "name": "x", "authority": { "scopes": ["tasks.read", "tasks.read"] } }),
            json!({ "name": "x", "authority": { "scopes": ["Tasks.Read"] } }),
            json!({ "name": "x", "authority": { "scopes": [""] } }),
            json!({ "name": "x", "authority": { "scopes": [] }, "extra": true }),
        ] {
            let resp = create(owner, self.workspace, new(), bad_body)
                .send()
                .await
                .unwrap();
            json_error(resp, StatusCode::BAD_REQUEST, "invalid_request").await;
        }
        assert_eq!(sp_count().await, before_count + 2);

        // 5. Privilege escalation / authority ceiling refusals return 403.
        for forbidden_scope in [
            "credentials.manage",
            "members.manage",
            "workspace.manage",
            "projects.manage",
            "integrations.manage",
            "session.self",
            "workspace.create",
            "agents.register",
            "agents.spawn",
            "agents.session",
            "tasks.cancel",
            "artifacts.delete",
            "tasks.review",
            "audit.read",
            "events.redrive",
            "secrets.read",
            "unknown.scope",
        ] {
            let resp = create(
                owner,
                self.workspace,
                new(),
                json!({
                    "name": "escalated",
                    "authority": { "scopes": ["tasks.read", forbidden_scope] },
                }),
            )
            .send()
            .await
            .unwrap();
            json_error(resp, StatusCode::FORBIDDEN, "permission_denied").await;
        }
        assert_eq!(sp_count().await, before_count + 2);

        // 6. Unauthorized callers (Admin, Member, Bearer tokens) are refused with 403;
        //    cross-workspace non-member gets 404.
        let valid_create = json!({ "name": "unauth", "authority": { "scopes": ["tasks.read"] } });
        for caller in [steward, reader] {
            let resp = create(caller, self.workspace, new(), valid_create.clone())
                .send()
                .await
                .unwrap();
            json_error(resp, StatusCode::FORBIDDEN, "permission_denied").await;
        }
        let owner_bearer = self
            .bearer(owner, &owner.principal, "credentials.manage")
            .await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let bearer_create = self
            .hub
            .post(&format!(
                "/v1/workspaces/{}/service-principals",
                self.workspace
            ))
            .bearer_auth(&owner_bearer)
            .header("Idempotency-Key", new().to_string())
            .json(&valid_create)
            .send()
            .await
            .unwrap();
        json_error(bearer_create, StatusCode::FORBIDDEN, "permission_denied").await;

        let cross_ws_create = create(steward, other_workspace, new(), valid_create)
            .send()
            .await
            .unwrap();
        json_error(cross_ws_create, StatusCode::NOT_FOUND, "not_found").await;
        assert_eq!(sp_count().await, before_count + 2);

        // 7. Attach real dependent authority (bearer token, project grant, subscription)
        //    and prove revocation atomically invalidates all of them.
        let raw_token_bytes = random_key();
        let service_token: String = raw_token_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut sha = Sha256::new();
        sha.update(b"aw/bearer/v1\0");
        sha.update(raw_token_bytes);
        let token_digest: [u8; 32] = sha.finalize().into();
        let service_token_id = new();
        sqlx::query(
            "INSERT INTO aw.api_tokens (
                workspace_id, api_token_id, principal_id, issued_by_principal_id,
                secret_hash, permission_ceiling, created_at, expires_at
             ) VALUES (
                $1, $2, $3, $4::uuid, $5, $6, clock_timestamp(),
                clock_timestamp() + interval '1 day'
             )",
        )
        .bind(workspace)
        .bind(service_token_id)
        .bind(service_uuid)
        .bind(&owner.principal)
        .bind(token_digest.as_slice())
        .bind(json!({ "scopes": ["workspace.read"] }))
        .execute(self.admin)
        .await
        .unwrap();

        let project_id = self.project(owner, "restricted").await;
        let grant_id = self
            .granted(self.grant(owner, &project_id, &service_id, READ))
            .await;
        let sub_id = new();
        sqlx::query(
            "INSERT INTO aw.subscriptions (
                workspace_id, subscription_id, subscriber_principal_id,
                event_scope, revision, created_at
             ) VALUES ($1, $2, $3, 'selected', 1, clock_timestamp())",
        )
        .bind(workspace)
        .bind(sub_id)
        .bind(service_uuid)
        .execute(self.admin)
        .await
        .unwrap();

        // Service bearer token authenticates before revocation.
        let live_check = self
            .hub
            .get("/v1/workspaces")
            .bearer_auth(&service_token)
            .send()
            .await
            .unwrap();
        json_ok(live_check, StatusCode::OK).await;

        let epoch_before = self.epoch().await;
        let revoke_key = new();
        let revoke_body = json!({ "expected_revision": "1", "reason": "decommissioned" });
        let revoked_resp = revoke(
            owner,
            self.workspace,
            &service_id,
            revoke_key,
            revoke_body.clone(),
        )
        .send()
        .await
        .unwrap();
        assert!(revoked_resp.headers().get("idempotent-replay").is_none());
        let revoked = json_ok(revoked_resp, StatusCode::OK).await;
        assert_eq!(revoked["principal_id"], service_id);
        assert_eq!(revoked["name"], "ci-reporter");
        assert_eq!(revoked["revision"], "2");
        assert_eq!(revoked["status"], "revoked");
        assert_eq!(revoked["authority"], json!({ "scopes": scopes }));
        assert!(self.epoch().await > epoch_before);

        // Service bearer token is immediately rejected after revocation.
        let dead_check = self
            .hub
            .get("/v1/workspaces")
            .bearer_auth(&service_token)
            .send()
            .await
            .unwrap();
        json_error(dead_check, StatusCode::UNAUTHORIZED, "invalid_credential").await;

        // DB confirms disabled principal, revision 2, revoked token, revoked grant, ended subscription.
        let db_revoked: (bool, i64, bool, bool, bool) = sqlx::query_as(
            "SELECT (SELECT disabled_at IS NOT NULL FROM aw.principals
                     WHERE workspace_id = $1 AND principal_id = $2),
                    (SELECT revision::bigint FROM aw.service_principals
                     WHERE workspace_id = $1 AND principal_id = $2),
                    (SELECT revoked_at IS NOT NULL FROM aw.api_tokens
                     WHERE workspace_id = $1 AND api_token_id = $3),
                    (SELECT revoked_at IS NOT NULL FROM aw.project_grants
                     WHERE workspace_id = $1 AND grant_id = $4::uuid),
                    (SELECT ended_at IS NOT NULL FROM aw.subscriptions
                     WHERE workspace_id = $1 AND subscription_id = $5)",
        )
        .bind(workspace)
        .bind(service_uuid)
        .bind(service_token_id)
        .bind(&grant_id)
        .bind(sub_id)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(db_revoked, (true, 2, true, true, true));

        let revoked_trail: (String, Value, Option<String>, i64) = sqlx::query_as(
            "SELECT e.event_type, e.payload, a.reason, a.target_version::bigint
             FROM aw.outbox_events e
             JOIN aw.audit_records a
               ON a.workspace_id = e.workspace_id AND a.operation_id = e.operation_id
             WHERE e.workspace_id = $1 AND e.operation_id = $2",
        )
        .bind(workspace)
        .bind(revoke_key)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(
            revoked_trail,
            (
                "credential.changed".to_owned(),
                json!({ "change": "invalidated" }),
                Some("decommissioned".to_owned()),
                2
            )
        );

        // 8. Revoke idempotency replay & key conflict.
        let revoke_replay = revoke(owner, self.workspace, &service_id, revoke_key, revoke_body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            revoke_replay
                .headers()
                .get("idempotent-replay")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        assert_eq!(json_ok(revoke_replay, StatusCode::OK).await, revoked);

        let revoke_key_conflict = revoke(
            owner,
            self.workspace,
            &service_id,
            revoke_key,
            json!({ "expected_revision": "1", "reason": "different reason" }),
        )
        .send()
        .await
        .unwrap();
        json_error(
            revoke_key_conflict,
            StatusCode::CONFLICT,
            "idempotency_conflict",
        )
        .await;

        // 9. Revision conflict, already-revoked, missing, cross-workspace, and non-service IDs.
        let wrong_rev = revoke(
            owner,
            self.workspace,
            &second_id,
            new(),
            json!({ "expected_revision": "2", "reason": "stale" }),
        )
        .send()
        .await
        .unwrap();
        json_error(wrong_rev, StatusCode::CONFLICT, "revision_conflict").await;

        let stale_revoked = revoke(
            owner,
            self.workspace,
            &service_id,
            new(),
            json!({ "expected_revision": "1", "reason": "repeat stale" }),
        )
        .send()
        .await
        .unwrap();
        json_error(stale_revoked, StatusCode::CONFLICT, "revision_conflict").await;

        let already_revoked = revoke(
            owner,
            self.workspace,
            &service_id,
            new(),
            json!({ "expected_revision": "2", "reason": "repeat current" }),
        )
        .send()
        .await
        .unwrap();
        json_error(already_revoked, StatusCode::CONFLICT, "invalid_transition").await;

        for (ws, target) in [
            (self.workspace, Uuid::new_v4().to_string()),
            (self.workspace, owner.principal.clone()),
            (other_workspace, second_id.clone()),
        ] {
            let resp = revoke(
                owner,
                ws,
                &target,
                new(),
                json!({ "expected_revision": "1", "reason": "missing" }),
            )
            .send()
            .await
            .unwrap();
            json_error(resp, StatusCode::NOT_FOUND, "not_found").await;
        }

        // 10. Unauthorized callers and concurrent role demotion cannot revoke.
        for caller in [steward, reader] {
            let resp = revoke(
                caller,
                self.workspace,
                &second_id,
                new(),
                json!({ "expected_revision": "1", "reason": "unauth" }),
            )
            .send()
            .await
            .unwrap();
            json_error(resp, StatusCode::FORBIDDEN, "permission_denied").await;
        }
        let bearer_revoke = self
            .hub
            .post(&format!(
                "/v1/workspaces/{}/service-principals/{second_id}/revoke",
                self.workspace
            ))
            .bearer_auth(&owner_bearer)
            .header("Idempotency-Key", new().to_string())
            .json(&json!({ "expected_revision": "1", "reason": "bearer" }))
            .send()
            .await
            .unwrap();
        json_error(bearer_revoke, StatusCode::FORBIDDEN, "permission_denied").await;

        // `rechecks` revokes `peer` as a member. Use the still-active `steward`.
        // Demoting `steward` from owner to admin while its revoke waits for the clock refuses it.
        self.sql(OWNER, &steward.principal).await;
        let raced = self
            .race(
                revoke(
                    steward,
                    self.workspace,
                    &second_id,
                    new(),
                    json!({ "expected_revision": "1", "reason": "raced" }),
                ),
                Some((ADMIN, &steward.principal)),
            )
            .await;
        json_error(raced, StatusCode::FORBIDDEN, "permission_denied").await;
        let still_active: bool = sqlx::query_scalar(
            "SELECT disabled_at IS NULL FROM aw.principals
             WHERE workspace_id = $1 AND principal_id = $2::uuid",
        )
        .bind(workspace)
        .bind(&second_id)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(still_active);
    }

    /// Update a project, connect a repository link, and archive that link.
    async fn project_repositories(&self, other_workspace: &str) {
        const ADMIN: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        const OWNER: &str =
            "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";
        const MEMBER: &str =
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid";
        let (owner, steward, reader) = (&self.owner, &self.steward, &self.reader);
        self.sql(ADMIN, &steward.principal).await;
        let workspace = self.workspace;
        let new = Uuid::new_v4;
        let patch = |who: &Person, project: &str, key: Uuid, body: Value| {
            self.hub
                .patch(&format!("/v1/workspaces/{workspace}/projects/{project}"))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let connect = |who: &Person, project: &str, key: Uuid, body: Value| {
            self.hub
                .post(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/repositories"
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let archive = |who: &Person, project: &str, repository: &str, key: Uuid, body: Value| {
            self.hub
                .post(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/repositories/{repository}/archive"
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };

        let project = self.project(owner, "restricted").await;
        let sibling = self.project(owner, "workspace").await;
        let policy = json!({
            "require_review": true,
            "allowed_reviewer_kinds": ["human"],
            "required_check_ids": ["ci.build"],
            "critical": false
        });
        let update_key = new();
        let update_body = json!({
            "expected_revision": "1",
            "name": "Ledger",
            "description": "Primary project",
            "review_policy": policy,
            "visibility": "workspace",
            "allow_cross_project_dependencies": true
        });
        let updated = json_ok(
            patch(owner, &project, update_key, update_body.clone())
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(updated["name"], "Ledger");
        assert_eq!(updated["description"], "Primary project");
        assert_eq!(updated["revision"], "2");
        assert_eq!(updated["visibility"], "workspace");
        assert_eq!(updated["review_policy"], policy);
        assert_eq!(updated["allow_cross_project_dependencies"], true);
        let replay = patch(owner, &project, update_key, update_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(replay.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(replay, StatusCode::OK).await, updated);
        json_error(
            patch(
                owner,
                &project,
                update_key,
                json!({ "expected_revision": "1", "name": "Other" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "idempotency_conflict",
        )
        .await;
        json_error(
            self.hub
                .patch(&format!("/v1/workspaces/{workspace}/projects/{project}"))
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .json(&json!({ "expected_revision": "2", "name": "Missing key" }))
                .send()
                .await
                .unwrap(),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;
        json_error(
            patch(
                owner,
                &project,
                new(),
                json!({ "expected_revision": "1", "name": "Stale" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "revision_conflict",
        )
        .await;
        json_error(
            patch(owner, &project, new(), json!({ "expected_revision": "2" }))
                .send()
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
        let seen = json_ok(
            self.hub
                .get(&format!("/v1/workspaces/{workspace}/projects/{project}"))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(seen["description"], "Primary project");
        assert_eq!(seen["revision"], "2");

        json_error(
            patch(
                reader,
                &project,
                new(),
                json!({ "expected_revision": "2", "name": "Nope" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            patch(
                steward,
                &project,
                new(),
                json!({ "expected_revision": "2", "name": "Nope" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        self.granted(self.grant(owner, &project, &steward.principal, MANAGE))
            .await;
        let designated = json_ok(
            patch(
                steward,
                &project,
                new(),
                json!({ "expected_revision": "2", "name": "Ledger" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(designated["revision"], "3");
        json_error(
            self.hub
                .patch(&format!(
                    "/v1/workspaces/{other_workspace}/projects/{project}"
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "2", "name": "Cross" }))
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        let owner_bearer = self.bearer(owner, &owner.principal, "projects.read").await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        json_error(
            self.hub
                .patch(&format!("/v1/workspaces/{workspace}/projects/{project}"))
                .bearer_auth(&owner_bearer)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "3", "name": "Bearer" }))
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;

        let connect_key = new();
        let connect_body = json!({
            "name": "hub",
            "remote_url": "https://git.example.test/hub.git"
        });
        let connected = json_ok(
            connect(owner, &project, connect_key, connect_body.clone())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let repository = connected["repository_id"].as_str().unwrap().to_owned();
        assert_eq!(connected["project_id"], project);
        assert_eq!(connected["name"], "hub");
        assert_eq!(connected["revision"], "1");
        assert_eq!(connected["status"], "active");
        assert_eq!(connected["remote_url"], "https://git.example.test/hub.git");
        let replay = connect(owner, &project, connect_key, connect_body)
            .send()
            .await
            .unwrap();
        assert_eq!(replay.headers()["idempotent-replay"], "true");
        json_error(
            connect(
                owner,
                &project,
                new(),
                json!({
                    "name": "hub-again",
                    "remote_url": "https://git.example.test/hub.git"
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        json_error(
            connect(
                owner,
                &project,
                new(),
                json!({ "name": "bad", "remote_url": "http://git.example.test/hub.git" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
        let shared = json_ok(
            connect(
                owner,
                &sibling,
                new(),
                json!({
                    "name": "ignored",
                    "remote_url": "https://git.example.test/hub.git"
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        assert_eq!(shared["repository_id"], repository);
        assert_eq!(shared["name"], "hub");
        let listed = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/repositories"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(listed["items"][0]["revision"], "1");
        assert_eq!(
            listed["items"][0]["remote_url"],
            "https://git.example.test/hub.git"
        );

        let archive_key = new();
        let archived = json_ok(
            archive(
                owner,
                &project,
                &repository,
                archive_key,
                json!({ "expected_revision": "1", "reason": "retired" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(archived["status"], "archived");
        assert_eq!(archived["revision"], "2");
        let replay = archive(
            owner,
            &project,
            &repository,
            archive_key,
            json!({ "expected_revision": "1", "reason": "retired" }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(replay.headers()["idempotent-replay"], "true");
        json_error(
            archive(
                owner,
                &project,
                &repository,
                new(),
                json!({ "expected_revision": "2", "reason": "again" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        let listed = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/repositories"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(listed["items"], json!([]));
        let sibling_list = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{sibling}/repositories"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(sibling_list["items"][0]["repository_id"], repository);
        assert_eq!(sibling_list["items"][0]["status"], "active");
        let repo_archived: Option<String> = sqlx::query_scalar(
            "SELECT archived_at::text FROM aw.repositories
             WHERE workspace_id = $1::uuid AND repository_id = $2::uuid",
        )
        .bind(workspace)
        .bind(&repository)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert!(repo_archived.is_none());
        json_error(
            connect(
                owner,
                &project,
                new(),
                json!({
                    "name": "hub",
                    "remote_url": "https://git.example.test/hub.git"
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;

        self.sql(OWNER, &steward.principal).await;
        let raced = self
            .race(
                patch(
                    steward,
                    &sibling,
                    new(),
                    json!({ "expected_revision": "1", "name": "Raced" }),
                ),
                Some((MEMBER, &steward.principal)),
            )
            .await;
        json_error(raced, StatusCode::FORBIDDEN, "permission_denied").await;
        let name: String = sqlx::query_scalar(
            "SELECT name FROM aw.projects WHERE workspace_id = $1::uuid AND project_id = $2::uuid",
        )
        .bind(workspace)
        .bind(&sibling)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(name, "Grants");
        self.sql(ADMIN, &steward.principal).await;
    }

    async fn member_grants(&self, other_workspace: &str) {
        const ADMIN: &str =
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid";
        let (owner, steward, reader) = (&self.owner, &self.steward, &self.reader);
        self.sql(ADMIN, &steward.principal).await;
        let workspace = self.workspace;
        let new = Uuid::new_v4;
        let members = json_ok(
            self.hub
                .get(&format!("/v1/workspaces/{workspace}/members"))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let membership = |role: &str, principal: &str| {
            members["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["principal_id"] == principal && item["role"] == role)
                .cloned()
                .unwrap()
        };
        let steward_row = membership("admin", &steward.principal);
        let owner_row = membership("owner", &owner.principal);
        let steward_revision = steward_row["revision"].as_str().unwrap().to_owned();
        let owner_revision = owner_row["revision"].as_str().unwrap().to_owned();
        let patch_member = |who: &Person, membership_id: &str, key: Uuid, body: Value| {
            self.hub
                .patch(&format!(
                    "/v1/workspaces/{workspace}/members/{membership_id}"
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let update_key = new();
        let update_body = json!({
            "expected_revision": steward_revision,
            "role": "viewer",
            "reason": "narrow access"
        });
        let updated = json_ok(
            patch_member(owner, &steward.principal, update_key, update_body.clone())
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(updated["role"], "viewer");
        assert_eq!(updated["status"], "active");
        assert_eq!(updated["membership_id"], steward.principal);
        let next_revision = updated["revision"].as_str().unwrap().to_owned();
        let replay = patch_member(owner, &steward.principal, update_key, update_body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(replay.headers()["idempotent-replay"], "true");
        assert_eq!(json_ok(replay, StatusCode::OK).await, updated);
        json_error(
            patch_member(
                owner,
                &steward.principal,
                update_key,
                json!({ "expected_revision": steward_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "idempotency_conflict",
        )
        .await;
        json_error(
            self.hub
                .patch(&format!(
                    "/v1/workspaces/{workspace}/members/{}",
                    steward.principal
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .json(&json!({ "expected_revision": next_revision, "role": "admin" }))
                .send()
                .await
                .unwrap(),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;
        json_error(
            patch_member(
                owner,
                &steward.principal,
                new(),
                json!({ "expected_revision": steward_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "revision_conflict",
        )
        .await;
        json_error(
            patch_member(
                owner,
                &owner.principal,
                new(),
                json!({ "expected_revision": owner_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "last_owner",
        )
        .await;
        json_error(
            patch_member(
                reader,
                &steward.principal,
                new(),
                json!({ "expected_revision": next_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            patch_member(
                steward,
                &steward.principal,
                new(),
                json!({ "expected_revision": next_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            self.hub
                .patch(&format!(
                    "/v1/workspaces/{other_workspace}/members/{}",
                    steward.principal
                ))
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": next_revision, "role": "admin" }))
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        let restored = json_ok(
            patch_member(
                owner,
                &steward.principal,
                new(),
                json!({ "expected_revision": next_revision, "role": "admin" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(restored["role"], "admin");

        let project = self.project(owner, "restricted").await;
        let first = self
            .granted(self.grant(owner, &project, &reader.principal, READ))
            .await;
        let second = self
            .granted(self.grant(owner, &project, &steward.principal, MANAGE))
            .await;
        let expired_grant = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.project_grants (
                workspace_id, grant_id, project_id, principal_id,
                permission_scope, granted_by_principal_id, revision, created_at, expires_at
             ) VALUES (
                $1::uuid, $2, $3::uuid, $4::uuid,
                '{\"scopes\":[\"tasks.read\"]}'::jsonb, $5::uuid, 1,
                now() - interval '2 hours', now() - interval '1 hour'
             )",
        )
        .bind(workspace)
        .bind(expired_grant)
        .bind(&project)
        .bind(&reader.principal)
        .bind(&owner.principal)
        .execute(self.admin)
        .await
        .unwrap();
        let listed = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let ids: Vec<_> = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["project_grant_id"].as_str().unwrap().to_owned())
            .collect();
        assert!(ids.contains(&first));
        assert!(ids.contains(&second));
        assert!(!ids.contains(&expired_grant.to_string()));
        assert!(
            listed["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["status"] == "active" && item["project_id"] == project)
        );
        let page = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants?limit=1"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        let cursor = page["next_cursor"].as_str().unwrap();
        let rest = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants?limit=1&page_cursor={cursor}"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(rest["items"].as_array().unwrap().len(), 1);
        json_error(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &reader.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        self.sql(ADMIN, &steward.principal).await;
        // Drop the manage grant so the admin is undesignated again.
        self.revoked(self.revoke(owner, &project, &second)).await;
        json_error(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &steward.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        self.granted(self.grant(owner, &project, &steward.principal, MANAGE))
            .await;
        let designated = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &steward.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert!(!designated["items"].as_array().unwrap().is_empty());
        json_error(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{other_workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        let after_revoke = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/projects/{project}/grants"
                ))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert!(
            after_revoke["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["project_grant_id"] != second)
        );
        self.sql(ADMIN, &steward.principal).await;
    }

    async fn session_lifecycle(&self) {
        let owner = &self.owner;
        let workspace = self.workspace;
        let new = Uuid::new_v4;
        let project = json_ok(
            self.signed(
                owner,
                "/projects",
                json!({
                    "name": "Sessions",
                    "review_policy": {},
                    "visibility": "workspace"
                }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await["project_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let agent = json_ok(
            self.signed(owner, "/agents", json!({ "display_name": "Heartbeat" }))
                .header("Idempotency-Key", new().to_string())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let other = json_ok(
            self.signed(owner, "/agents", json!({ "display_name": "Other session" }))
                .header("Idempotency-Key", new().to_string())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        json_ok(
            self.grant(
                owner,
                &project,
                &agent,
                &[
                    "tasks.read",
                    "tasks.claim",
                    "tasks.update",
                    "operations.read",
                ],
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let issue = |principal: &str| {
            self.signed(
                owner,
                "/credentials",
                json!({
                    "principal_id": principal,
                    "authority": { "scopes": [
                        "agents.session", "tasks.read", "tasks.claim", "tasks.update",
                        "operations.read"
                    ]},
                    "expires_at": self.expires
                }),
            )
        };
        let holder = json_ok(issue(&agent).send().await.unwrap(), StatusCode::CREATED).await;
        let other_holder = json_ok(issue(&other).send().await.unwrap(), StatusCode::CREATED).await;
        let token = holder["token"].as_str().unwrap();
        let other_token = other_holder["token"].as_str().unwrap();
        let opened = json_ok(
            self.hub
                .post(&format!(
                    "/v1/workspaces/{workspace}/agents/{agent}/sessions"
                ))
                .bearer_auth(token)
                .header("Idempotency-Key", new().to_string())
                .json(
                    &json!({"negotiation":{"client_kind":"cli","client_version":"1",
                    "versions":["1.0"],"capabilities":["tasks.claim"]}}),
                )
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let session = opened["session_id"].as_str().unwrap().to_owned();
        let session_url = format!("/v1/workspaces/{workspace}/agents/{agent}/sessions/{session}");
        let before = json_ok(
            self.hub
                .get(&session_url)
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(before["presence"], "unknown");
        let beat_key = new();
        let beat = |key: Uuid, body: Value| {
            self.hub
                .post(&format!("{session_url}/heartbeat"))
                .bearer_auth(token)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let heartbeat = json_ok(
            beat(beat_key, json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(heartbeat["presence"], "online");
        assert_eq!(heartbeat["lifecycle"], "active");
        assert_eq!(heartbeat["session_id"], session);
        let replay = self
            .hub
            .post(&format!("{session_url}/heartbeat"))
            .bearer_auth(token)
            .header("Idempotency-Key", beat_key.to_string())
            .json(&json!({ "work_state": "working" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            replay
                .headers()
                .get("idempotent-replay")
                .and_then(|value| value.to_str().ok()),
            Some("true")
        );
        assert_eq!(json_ok(replay, StatusCode::OK).await, heartbeat);
        json_error(
            self.hub
                .post(&format!("{session_url}/heartbeat"))
                .bearer_auth(other_token)
                .header("Idempotency-Key", beat_key.to_string())
                .json(&json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        json_error(
            beat(beat_key, json!({ "work_state": "idle" }))
                .send()
                .await
                .unwrap(),
            StatusCode::CONFLICT,
            "idempotency_conflict",
        )
        .await;
        json_error(
            self.hub
                .post(&format!("{session_url}/heartbeat"))
                .bearer_auth(token)
                .json(&json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::PRECONDITION_FAILED,
            "precondition_required",
        )
        .await;
        json_error(
            beat(new(), json!({ "work_state": "flying" }))
                .send()
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
        json_error(
            self.hub
                .post(&format!("{session_url}/heartbeat"))
                .header("Origin", ORIGIN)
                .header("Cookie", &owner.cookie)
                .header("X-AW-CSRF", &owner.csrf)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            self.hub
                .post(&format!("{session_url}/heartbeat"))
                .bearer_auth(other_token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        let observed = json_ok(
            self.hub
                .get(&session_url)
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(observed["presence"], "online");
        let directory = json_ok(
            self.hub
                .get(&format!("/v1/workspaces/{workspace}/agents/{agent}"))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(directory["presence"], "online");
        assert_eq!(directory["work_state"], "working");
        let task = json_ok(
            self.signed(
                owner,
                "/tasks",
                json!({
                    "project_id": project,
                    "title": "Held by session",
                    "description": "Close recovers this attempt.",
                    "priority": 0,
                    "acceptance_criteria": ["recovered"]
                }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let task_id = task["task_id"].as_str().unwrap().to_owned();
        let claimed = json_ok(
            self.hub
                .post(&format!("/v1/workspaces/{workspace}/tasks/{task_id}/claim"))
                .bearer_auth(token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": task["revision"], "session_id": session }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let lease_id = claimed["lease"]["lease_id"].as_str().unwrap().to_owned();
        let lease_before = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}"
                ))
                .bearer_auth(token)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        json_ok(
            beat(new(), json!({ "work_state": "working" }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let lease_after = json_ok(
            self.hub
                .get(&format!(
                    "/v1/workspaces/{workspace}/tasks/{task_id}/leases/{lease_id}"
                ))
                .bearer_auth(token)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(lease_after["expires_at"], lease_before["expires_at"]);
        assert_eq!(lease_after["generation"], lease_before["generation"]);
        let close_key = new();
        json_error(
            self.hub
                .post(&format!("{session_url}/close"))
                .bearer_auth(token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "9", "reason": "stale" }))
                .send()
                .await
                .unwrap(),
            StatusCode::CONFLICT,
            "revision_conflict",
        )
        .await;
        let closed = json_ok(
            self.hub
                .post(&format!("{session_url}/close"))
                .bearer_auth(token)
                .header("Idempotency-Key", close_key.to_string())
                .json(&json!({ "expected_revision": "1", "reason": "worker stopped" }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(closed["lifecycle"], "stopped");
        assert_eq!(closed["presence"], "offline");
        assert_eq!(closed["revision"], "2");
        assert!(closed["ended_at"].is_string());
        let close_replay = self
            .hub
            .post(&format!("{session_url}/close"))
            .bearer_auth(token)
            .header("Idempotency-Key", close_key.to_string())
            .json(&json!({ "expected_revision": "1", "reason": "worker stopped" }))
            .send()
            .await
            .unwrap();
        assert_eq!(json_ok(close_replay, StatusCode::OK).await, closed);
        json_error(
            beat(new(), json!({ "work_state": "idle" }))
                .send()
                .await
                .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        json_error(
            self.hub
                .post(&format!("{session_url}/close"))
                .bearer_auth(token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "2", "reason": "again" }))
                .send()
                .await
                .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        let lost = json_ok(
            self.hub
                .get(&format!("/v1/workspaces/{workspace}/tasks/{task_id}"))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(lost["status"], "worker_lost");
        let recovery: (String, String) = sqlx::query_as(
            "SELECT state, observed_loss_cause FROM aw.recovery_packages
             WHERE task_id = $1::uuid",
        )
        .bind(&task_id)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(recovery.1, "session_closed");
        let lease_state: String =
            sqlx::query_scalar("SELECT state FROM aw.task_leases WHERE lease_id = $1::uuid")
                .bind(&lease_id)
                .fetch_one(self.admin)
                .await
                .unwrap();
        assert_eq!(lease_state, "revoked");
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT reported_work_state FROM aw.agent_sessions WHERE session_id = $1::uuid",
        )
        .bind(&session)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(stored.as_deref(), Some("working"));
    }

    async fn agent_registry_mutations(&self) {
        let owner = &self.owner;
        let workspace = self.workspace;
        let new = Uuid::new_v4;
        let project = json_ok(
            self.signed(
                owner,
                "/projects",
                json!({
                    "name": "Registry",
                    "review_policy": {},
                    "visibility": "workspace"
                }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await["project_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let agent = json_ok(
            self.signed(owner, "/agents", json!({ "display_name": "Mutable" }))
                .header("Idempotency-Key", new().to_string())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        json_ok(
            self.grant(
                owner,
                &project,
                &agent,
                &["tasks.read", "tasks.claim", "operations.read"],
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let issued = json_ok(
            self.signed(
                owner,
                "/credentials",
                json!({
                    "principal_id": agent,
                    "authority": { "scopes": [
                        "agents.session", "agents.read", "tasks.read", "tasks.claim",
                        "operations.read"
                    ]},
                    "expires_at": self.expires
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let token = issued["token"].as_str().unwrap().to_owned();
        let agent_url = format!("/v1/workspaces/{workspace}/agents/{agent}");
        let patch = |who: &Person, key: Uuid, body: Value| {
            self.hub
                .patch(&agent_url)
                .header("Origin", ORIGIN)
                .header("Cookie", &who.cookie)
                .header("X-AW-CSRF", &who.csrf)
                .header("Idempotency-Key", key.to_string())
                .json(&body)
        };
        let update_key = new();
        let updated = json_ok(
            patch(
                owner,
                update_key,
                json!({
                    "expected_revision": "1",
                    "display_name": "Narrowed",
                    "authority": { "scopes": ["agents.session", "agents.read"] }
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(updated["display_name"], "Narrowed");
        assert_eq!(updated["revision"], "2");
        assert_eq!(
            updated["authority"]["scopes"],
            json!(["agents.session", "agents.read"])
        );
        let replay = patch(
            owner,
            update_key,
            json!({
                "expected_revision": "1",
                "display_name": "Narrowed",
                "authority": { "scopes": ["agents.session", "agents.read"] }
            }),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(
            replay
                .headers()
                .get("idempotent-replay")
                .and_then(|value| value.to_str().ok()),
            Some("true")
        );
        assert_eq!(json_ok(replay, StatusCode::OK).await, updated);
        json_error(
            patch(
                owner,
                update_key,
                json!({ "expected_revision": "1", "display_name": "Other" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "idempotency_conflict",
        )
        .await;
        json_error(
            patch(
                owner,
                new(),
                json!({ "expected_revision": "9", "display_name": "Stale" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "revision_conflict",
        )
        .await;
        json_error(
            patch(
                owner,
                new(),
                json!({
                    "expected_revision": "2",
                    "authority": { "scopes": ["agents.session", "agents.read", "tasks.claim"] }
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            self.hub
                .patch(&agent_url)
                .bearer_auth(&token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "2", "display_name": "Self" }))
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            patch(
                &self.reader,
                new(),
                json!({ "expected_revision": "2", "display_name": "Peer" }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        let directory = json_ok(
            self.hub
                .get(&agent_url)
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(
            directory["authority"]["scopes"],
            json!(["agents.session", "agents.read"])
        );
        let opened = json_ok(
            self.hub
                .post(&format!("{agent_url}/sessions"))
                .bearer_auth(&token)
                .header("Idempotency-Key", new().to_string())
                .json(
                    &json!({"negotiation":{"client_kind":"cli","client_version":"1",
                    "versions":["1.0"],"capabilities":["tasks.claim"]}}),
                )
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let session = opened["session_id"].as_str().unwrap().to_owned();
        let task = json_ok(
            self.signed(
                owner,
                "/tasks",
                json!({
                    "project_id": project,
                    "title": "Held by agent",
                    "description": "Deregister recovers this attempt.",
                    "priority": 0,
                    "acceptance_criteria": ["recovered"]
                }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let task_id = task["task_id"].as_str().unwrap().to_owned();
        json_error(
            self.hub
                .post(&format!("/v1/workspaces/{workspace}/tasks/{task_id}/claim"))
                .bearer_auth(&token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": task["revision"], "session_id": session }))
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        json_error(
            patch(
                owner,
                new(),
                json!({
                    "expected_revision": "2",
                    "authority": { "scopes": [
                        "agents.session", "agents.read", "tasks.read", "tasks.claim",
                        "operations.read"
                    ] }
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
        let worker = json_ok(
            self.signed(owner, "/agents", json!({ "display_name": "Worker" }))
                .header("Idempotency-Key", new().to_string())
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await["agent_id"]
            .as_str()
            .unwrap()
            .to_owned();
        json_ok(
            self.grant(
                owner,
                &project,
                &worker,
                &["tasks.read", "tasks.claim", "operations.read"],
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await;
        let worker_token = json_ok(
            self.signed(
                owner,
                "/credentials",
                json!({
                    "principal_id": worker,
                    "authority": { "scopes": [
                        "agents.session", "tasks.read", "tasks.claim", "operations.read"
                    ]},
                    "expires_at": self.expires
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::CREATED,
        )
        .await["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let worker_session = json_ok(
            self.hub
                .post(&format!(
                    "/v1/workspaces/{workspace}/agents/{worker}/sessions"
                ))
                .bearer_auth(&worker_token)
                .header("Idempotency-Key", new().to_string())
                .json(
                    &json!({"negotiation":{"client_kind":"cli","client_version":"1",
                    "versions":["1.0"],"capabilities":["tasks.claim"]}}),
                )
                .send()
                .await
                .unwrap(),
            StatusCode::CREATED,
        )
        .await["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let claimed = json_ok(
            self.hub
                .post(&format!("/v1/workspaces/{workspace}/tasks/{task_id}/claim"))
                .bearer_auth(&worker_token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({
                    "expected_revision": task["revision"],
                    "session_id": worker_session
                }))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        let lease_id = claimed["lease"]["lease_id"].as_str().unwrap().to_owned();
        let deregister_key = new();
        let deregistered = json_ok(
            self.signed(
                owner,
                &format!("/agents/{worker}/deregister"),
                json!({ "expected_revision": "1", "reason": "retired" }),
            )
            .header("Idempotency-Key", deregister_key.to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(deregistered["lifecycle"], "stopped");
        assert_eq!(deregistered["presence"], "offline");
        assert_eq!(deregistered["revision"], "2");
        let deregister_replay = self
            .signed(
                owner,
                &format!("/agents/{worker}/deregister"),
                json!({ "expected_revision": "1", "reason": "retired" }),
            )
            .header("Idempotency-Key", deregister_key.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(
            json_ok(deregister_replay, StatusCode::OK).await,
            deregistered
        );
        json_error(
            self.signed(
                owner,
                &format!("/agents/{worker}/deregister"),
                json!({ "expected_revision": "2", "reason": "again" }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::CONFLICT,
            "invalid_transition",
        )
        .await;
        json_error(
            self.hub
                .post(&format!(
                    "/v1/workspaces/{workspace}/agents/{worker}/sessions/{worker_session}/heartbeat"
                ))
                .bearer_auth(&worker_token)
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "work_state": "idle" }))
                .send()
                .await
                .unwrap(),
            StatusCode::UNAUTHORIZED,
            "invalid_credential",
        )
        .await;
        let lost = json_ok(
            self.hub
                .get(&format!("/v1/workspaces/{workspace}/tasks/{task_id}"))
                .header("Cookie", &owner.cookie)
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(lost["status"], "worker_lost");
        let recovery: (String, String) = sqlx::query_as(
            "SELECT state, observed_loss_cause FROM aw.recovery_packages
             WHERE task_id = $1::uuid",
        )
        .bind(&task_id)
        .fetch_one(self.admin)
        .await
        .unwrap();
        assert_eq!(recovery.1, "agent_deregistered");
        let lease_state: String =
            sqlx::query_scalar("SELECT state FROM aw.task_leases WHERE lease_id = $1::uuid")
                .bind(&lease_id)
                .fetch_one(self.admin)
                .await
                .unwrap();
        assert_eq!(lease_state, "revoked");
        json_error(
            self.signed(
                &self.reader,
                &format!("/agents/{agent}/deregister"),
                json!({ "expected_revision": "2", "reason": "no" }),
            )
            .header("Idempotency-Key", new().to_string())
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
        json_error(
            self.hub
                .post(&format!("{agent_url}/deregister"))
                .header("Idempotency-Key", new().to_string())
                .json(&json!({ "expected_revision": "2", "reason": "cookie missing csrf" }))
                .send()
                .await
                .unwrap(),
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        )
        .await;
    }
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
    let hub = Hub::launch(runtime_url.as_str(), &setup_secret).await;
    let expires = credential_expiry();

    let wrong_origin = hub
        .post("/v1/auth/bootstrap")
        .header("Origin", "https://evil.example")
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
    json_error(wrong_origin, StatusCode::FORBIDDEN, "origin_rejected").await;

    let created = hub
        .post("/v1/auth/bootstrap")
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
            "setup_secret": setup_secret,
            "email": "other@example.test",
            "password": owner_password,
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
        .header("Idempotency-Key", Uuid::new_v4().to_string())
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

    let narrow_read = hub
        .get(&format!("/v1/workspaces/{workspace_a}"))
        .header("Authorization", format!("Bearer {bearer_a}"))
        .send()
        .await
        .unwrap();
    json_ok(narrow_read, StatusCode::OK).await;
    let narrow_write = hub
        .post(&format!("/v1/workspaces/{workspace_a}/projects"))
        .header("Authorization", format!("Bearer {bearer_a}"))
        .json(&json!({
            "name": "Narrow write",
            "review_policy": {}
        }))
        .send()
        .await
        .unwrap();
    json_error(narrow_write, StatusCode::FORBIDDEN, "permission_denied").await;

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

    let member_password = random_secret();
    let accepted = hub
        .post("/v1/auth/invitations/accept")
        .header("Origin", ORIGIN)
        .json(&json!({
            "invite_secret": invite_secret,
            "email": "member@example.test",
            "password": member_password,
            "display_name": "Member"
        }))
        .send()
        .await
        .unwrap();
    let member_cookie = cookie_from(&accepted);
    let accepted_body = json_ok(accepted, StatusCode::OK).await;
    let member_csrf = accepted_body["identity"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let member_principal = accepted_body["identity"]["principal_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let impersonate = hub
        .post(&format!("/v1/workspaces/{workspace_a}/credentials"))
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .json(&json!({
            "principal_id": owner_principal,
            "authority": { "scopes": ["workspace.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    json_error(impersonate, StatusCode::FORBIDDEN, "permission_denied").await;
    let own_credential = hub
        .post(&format!("/v1/workspaces/{workspace_a}/credentials"))
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .json(&json!({
            "principal_id": member_principal,
            "authority": { "scopes": ["workspace.read"] },
            "expires_at": expires
        }))
        .send()
        .await
        .unwrap();
    json_ok(own_credential, StatusCode::CREATED).await;

    // Fixed UUID ordering puts a concealed row between two visible rows. It
    // must not consume a page slot or surface when using the owner session.
    let a = Uuid::parse_str(&workspace_a).unwrap();
    let b = Uuid::parse_str(&workspace_b).unwrap();
    let public_one = Uuid::from_u128(1001);
    let hidden = Uuid::from_u128(1002);
    let public_two = Uuid::from_u128(1003);
    for (ws, id, name, visibility) in [
        (a, public_one, "First", "workspace"),
        (a, hidden, "Restricted", "restricted"),
        (a, public_two, "Last", "workspace"),
        (b, public_one, "Other workspace", "workspace"),
    ] {
        sqlx::query(
            "INSERT INTO aw.projects (workspace_id,project_id,name,visibility,policy,created_at)
            VALUES ($1,$2,$3,$4,$5,clock_timestamp())",
        )
        .bind(ws)
        .bind(id)
        .bind(name)
        .bind(visibility)
        .bind(json!({"private_note":"never-disclose"}))
        .execute(&admin)
        .await
        .unwrap();
    }
    let projects_url = format!("/v1/workspaces/{workspace_a}/projects");
    let get_projects = |suffix: &str, session: &str| {
        hub.get(&format!("{projects_url}{suffix}"))
            .header("Cookie", session)
            .send()
    };
    let get_project = |workspace: &str, project: Uuid, session: &str| {
        hub.get(&format!("/v1/workspaces/{workspace}/projects/{project}"))
            .header("Cookie", session)
            .send()
    };
    let first = json_ok(
        get_projects("?limit=1", &cookie).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(first["items"][0]["project_id"], public_one.to_string());
    assert_eq!(
        first["items"][0]["review_policy"],
        json!({
            "require_review":false,"allowed_reviewer_kinds":[],"required_check_ids":[],"critical":false
        })
    );
    assert!(!first.to_string().contains("private_note"));
    let direct = get_project(&workspace_a, public_one, &cookie)
        .await
        .unwrap();
    assert!(direct.headers().contains_key("x-request-id"));
    assert_eq!(json_ok(direct, StatusCode::OK).await, first["items"][0]);
    json_error(
        hub.get(&format!("{projects_url}/{public_one}?limit=1"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    json_error(
        hub.get(&format!("{projects_url}/{public_one}"))
            .header("Authorization", format!("Bearer {bearer_a}"))
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    let other = json_ok(
        get_project(&workspace_b, public_one, &cookie)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(other["name"], "Other workspace");
    for (workspace, project, session) in [
        (workspace_a.as_str(), hidden, cookie.as_str()),
        (workspace_b.as_str(), public_two, cookie.as_str()),
        (workspace_b.as_str(), public_one, member_cookie.as_str()),
    ] {
        json_error(
            get_project(workspace, project, session).await.unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = json_ok(
        get_projects(&format!("?limit=1&page_cursor={cursor}"), &cookie)
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(next["items"][0]["name"], "Last");
    assert!(next["next_cursor"].is_null());
    json_error(
        get_projects(&format!("?limit=1&page_cursor={cursor}"), &member_cookie)
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    json_error(
        hub.get(&projects_url)
            .header("Authorization", format!("Bearer {bearer_a}"))
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    json_error(
        hub.get(&format!("/v1/workspaces/{workspace_b}/projects"))
            .header("Cookie", &member_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    let grant_url = format!("{projects_url}/{hidden}/grants");
    let grant = json_ok(
        hub.post(&grant_url)
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(
                &json!({"principal_id":member_principal,"authority":{"scopes":["projects.read"]}}),
            )
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let granted = json_ok(
        get_projects("", &member_cookie).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(granted["items"].as_array().unwrap().len(), 3);
    assert_eq!(granted["items"][1]["project_id"], hidden.to_string());
    assert_eq!(
        json_ok(
            get_project(&workspace_a, hidden, &member_cookie)
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await,
        granted["items"][1]
    );
    let grant_id = grant["project_grant_id"].as_str().unwrap();
    json_ok(
        hub.post(&format!("{grant_url}/{grant_id}/revoke"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"expected_revision":"1","reason":"collection regression"}))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let revoked = json_ok(
        get_projects("", &member_cookie).await.unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(revoked["items"].as_array().unwrap().len(), 2);
    assert!(!revoked.to_string().contains(&hidden.to_string()));
    json_error(
        get_project(&workspace_a, hidden, &member_cookie)
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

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
            "authority": { "scopes": [] }
        }))
        .send()
        .await
        .unwrap();
    let agent = json_ok(agent, StatusCode::CREATED).await;
    let agent_id = agent["agent_id"].as_str().unwrap().to_owned();
    assert!(agent.get("token").is_none());

    // A read token alone is not a restricted project grant. Both the active
    // root agent and its owner must have a current grant for the action.
    let reader = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin",ORIGIN).header("Cookie",&cookie).header("X-AW-CSRF",&csrf)
            .json(&json!({"principal_id":agent_id,"authority":{"scopes":["projects.read"]},"expires_at":expires}))
            .send().await.unwrap(),
        StatusCode::CREATED,
    ).await;
    let agent_auth = format!("Bearer {}", reader["token"].as_str().unwrap());

    // Authority the Hub cannot enforce or store, unknown fields and scopes outside
    // the contract are refused after authentication and before anything is written.
    let authority_rows = || {
        sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM aw.api_tokens),
                    (SELECT count(*) FROM aw.api_tokens WHERE revoked_at IS NOT NULL),
                    (SELECT count(*) FROM aw.principals),
                    (SELECT count(*) FROM aw.agents),
                    (SELECT count(*) FROM aw.project_grants)",
        )
        .fetch_one(&admin)
    };
    let before = authority_rows().await.unwrap();
    let credentials = format!("/v1/workspaces/{workspace_a}/credentials");
    let agents = format!("/v1/workspaces/{workspace_a}/agents");
    let children = format!("{agents}/{agent_id}/children");
    let rotate = format!(
        "{credentials}/{}/rotate",
        reader["credential"]["credential_id"].as_str().unwrap()
    );
    let id = Uuid::new_v4().to_string();
    let scoped = json!({"scopes":["projects.read"]});
    let mut refused_authority = vec![
        json!({"scopes":["projects.read"],"project_ids":[id]}),
        json!({"scopes":["projects.read"],"project_ids":[]}),
        json!({"scopes":["projects.read"],"task_ids":[id]}),
        json!({"scopes":["projects.read"],"resource_prefixes":["src/"]}),
        json!({"scopes":["projects.read"],"read_only":true}),
        json!({"scopes":["projects.read","projects.read"]}),
        json!({"scopes":["Projects.Read"]}),
        json!({"scopes":["projects read"]}),
        json!({"scopes":[""]}),
        json!({"scopes":["a".repeat(101)]}),
    ];
    refused_authority.push(json!({"scopes":(0..101).map(|n| format!("s{n}")).collect::<Vec<_>>()}));
    let mut attempts = Vec::new();
    for authority in &refused_authority {
        attempts.push((
            &credentials,
            json!({"principal_id":agent_id,"authority":authority,"expires_at":expires}),
        ));
        attempts.push((
            &agents,
            json!({"display_name":"Narrow","authority":authority}),
        ));
        attempts.push((
            &children,
            json!({"display_name":"Narrow","authority":authority}),
        ));
        attempts.push((
            &grant_url,
            json!({"principal_id":owner_principal,"authority":authority}),
        ));
    }
    attempts.push((
        &credentials,
        json!({"principal_id":agent_id,"authority":scoped,"expires_at":expires,"task_ids":[id]}),
    ));
    // Registration stores no authority, so scopes valid elsewhere are refused too.
    for path in [&agents, &children] {
        for body in [
            json!({"display_name":"Narrow","authority":scoped}),
            json!({"display_name":"Narrow","authority":{"scopes":["agents.session","tasks.read"]}}),
            json!({"display_name":"Narrow","lifetime_expires_at":expires}),
        ] {
            attempts.push((path, body));
        }
    }
    attempts.push((
        &grant_url,
        json!({"principal_id":owner_principal,"authority":scoped,"expires_at":expires}),
    ));
    attempts.push((
        &rotate,
        json!({"expected_revision":"1","authority":{"scopes":[]}}),
    ));
    let mut accepted = Vec::new();
    for (path, body) in attempts {
        let anonymous = hub.post(path).header("Origin", ORIGIN).json(&body);
        json_error(
            anonymous.send().await.unwrap(),
            StatusCode::UNAUTHORIZED,
            "authentication_required",
        )
        .await;
        let response = hub
            .post(path)
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&body)
            .send()
            .await
            .unwrap();
        if response.status() == StatusCode::BAD_REQUEST {
            json_error(response, StatusCode::BAD_REQUEST, "invalid_request").await;
        } else {
            accepted.push(format!("{} {path} {body}", response.status()));
        }
    }
    assert!(accepted.is_empty(), "not refused: {accepted:#?}");
    assert_eq!(authority_rows().await.unwrap(), before);
    let as_agent = |suffix: &str| {
        hub.get(&format!("{projects_url}{suffix}"))
            .header("Authorization", &agent_auth)
            .send()
    };
    let grant_read = |principal: &str| {
        hub.post(&grant_url)
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":principal,"authority":{"scopes":["projects.read"]}}))
            .send()
    };
    let revoke_read = |grant: &Value| {
        hub.post(&format!(
            "{grant_url}/{}/revoke",
            grant["project_grant_id"].as_str().unwrap()
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({"expected_revision":"1","reason":"reader grant regression"}))
        .send()
    };

    let owner_grant = json_ok(
        grant_read(&owner_principal).await.unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let owner_only = json_ok(as_agent("").await.unwrap(), StatusCode::OK).await;
    assert_eq!(owner_only, revoked);
    let direct_as_agent = |project: Uuid| {
        hub.get(&format!("{projects_url}/{project}"))
            .header("Authorization", &agent_auth)
            .send()
    };
    assert_eq!(
        json_ok(direct_as_agent(public_one).await.unwrap(), StatusCode::OK).await,
        first["items"][0]
    );
    json_error(
        direct_as_agent(hidden).await.unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    let agent_grant = json_ok(grant_read(&agent_id).await.unwrap(), StatusCode::CREATED).await;
    let both = json_ok(as_agent("").await.unwrap(), StatusCode::OK).await;
    assert_eq!(both["items"].as_array().unwrap().len(), 3);
    assert_eq!(both["items"][1]["project_id"], hidden.to_string());
    assert_eq!(
        json_ok(direct_as_agent(hidden).await.unwrap(), StatusCode::OK).await,
        both["items"][1]
    );
    let before_revocation = json_ok(as_agent("?limit=1").await.unwrap(), StatusCode::OK).await;
    let continuation = before_revocation["next_cursor"].as_str().unwrap();
    json_ok(revoke_read(&agent_grant).await.unwrap(), StatusCode::OK).await;
    json_error(
        as_agent(&format!("?limit=1&page_cursor={continuation}"))
            .await
            .unwrap(),
        StatusCode::CONFLICT,
        "scope_changed",
    )
    .await;
    assert_eq!(
        json_ok(as_agent("").await.unwrap(), StatusCode::OK).await,
        owner_only
    );
    json_ok(grant_read(&agent_id).await.unwrap(), StatusCode::CREATED).await;
    assert_eq!(
        json_ok(as_agent("").await.unwrap(), StatusCode::OK).await,
        both
    );
    json_ok(revoke_read(&owner_grant).await.unwrap(), StatusCode::OK).await;
    assert_eq!(
        json_ok(as_agent("").await.unwrap(), StatusCode::OK).await,
        owner_only
    );

    let other_projects = format!("/v1/workspaces/{workspace_b}/projects");
    for path in [
        &other_projects,
        &format!("/v1/workspaces/{}/projects", Uuid::new_v4()),
    ] {
        json_error(
            hub.get(path)
                .header("Authorization", &agent_auth)
                .send()
                .await
                .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    let reader_id = reader["credential"]["credential_id"].as_str().unwrap();
    json_ok(
        hub.post(&format!(
            "/v1/workspaces/{workspace_a}/credentials/{reader_id}/revoke"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({"expected_revision":"1","reason":"reader token regression"}))
        .send()
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    for path in [&projects_url, &other_projects] {
        json_error(
            hub.get(path)
                .header("Authorization", &agent_auth)
                .send()
                .await
                .unwrap(),
            StatusCode::UNAUTHORIZED,
            "invalid_credential",
        )
        .await;
    }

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

    // Registry reads and their continuation use real Hub/store authorization.
    // Neither membership alone nor the parent's ownership proves child visibility.
    let agents_url = format!("/v1/workspaces/{workspace_a}/agents");
    let directory = json_ok(
        hub.get(&agents_url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(directory["items"].as_array().unwrap().len(), 1);
    assert_eq!(directory["items"][0]["agent_id"], agent_id);
    assert_eq!(directory["items"][0]["presence"], "unknown");
    assert!(directory["next_cursor"].is_null());
    let limited = json_ok(
        hub.get(&agents_url)
            .header("Cookie", &member_cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(limited, json!({"items":[], "next_cursor": null}));
    json_error(
        hub.get(&agents_url).send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    let second = hub
        .post(&agents_url)
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({"display_name":"Other owned agent"}))
        .send()
        .await
        .unwrap();
    let second = json_ok(second, StatusCode::CREATED).await;
    // Internal cursor regression: the signed expiry must be 15 minutes
    // from the disposable database clock, even though Hub serves the bytes.
    let db_micros = "SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000000)::bigint";
    let before: i64 = sqlx::query_scalar(db_micros)
        .fetch_one(&admin)
        .await
        .unwrap();
    let first_page = json_ok(
        hub.get(&format!("{agents_url}?limit=1"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let next = first_page["next_cursor"].as_str().unwrap();
    let after: i64 = sqlx::query_scalar(db_micros)
        .fetch_one(&admin)
        .await
        .unwrap();
    let cutoff: i64 = next.split('.').nth(3).unwrap().parse().unwrap();
    let ttl = 15 * 60 * 1_000_000;
    assert!((before + ttl..=after + ttl).contains(&cutoff));
    json_error(
        hub.get(&format!("{agents_url}?limit=2&page_cursor={next}"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    let second_page = json_ok(
        hub.get(&format!("{agents_url}?limit=1&page_cursor={next}"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert!(second_page["next_cursor"].is_null());
    let ids = [
        first_page["items"][0]["agent_id"].as_str().unwrap(),
        second_page["items"][0]["agent_id"].as_str().unwrap(),
    ];
    assert!(
        ids.contains(&agent_id.as_str()) && ids.contains(&second["agent_id"].as_str().unwrap())
    );

    let rotating = hub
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
    let rotating = json_ok(rotating, StatusCode::CREATED).await;
    let rotating_token = rotating["token"].as_str().unwrap().to_owned();
    json_error(
        hub.get(&agents_url)
            .bearer_auth(&rotating_token)
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    // The single read uses the list's row rule and projection.
    let agent_url = format!("{agents_url}/{agent_id}");
    let second_id = second["agent_id"].as_str().unwrap();
    let second_url = format!("{agents_url}/{second_id}");
    let listed = json_ok(
        hub.get(&agents_url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    for item in listed["items"].as_array().unwrap() {
        let url = format!("{agents_url}/{}", item["agent_id"].as_str().unwrap());
        let single = hub
            .get(&url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(&json_ok(single, StatusCode::OK).await, item);
    }
    let selfread = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":agent_id,"authority":{"scopes":["agents.read"]},"expires_at":expires}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let selfread = selfread["token"].as_str().unwrap();
    let own = json_ok(
        hub.get(&agent_url)
            .bearer_auth(selfread)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(own["agent_id"], agent_id);
    for url in [
        second_url.clone(),
        format!("/v1/workspaces/{workspace_b}/agents/{agent_id}"),
    ] {
        let denied = hub.get(&url).bearer_auth(selfread).send().await.unwrap();
        json_error(denied, StatusCode::NOT_FOUND, "not_found").await;
    }
    for (url, session) in [
        (agent_url.clone(), &member_cookie),
        (
            format!("{agents_url}/{}", child["agent_id"].as_str().unwrap()),
            &cookie,
        ),
        (format!("{agents_url}/{}", Uuid::new_v4()), &cookie),
    ] {
        let denied = hub
            .get(&url)
            .header("Cookie", session)
            .send()
            .await
            .unwrap();
        json_error(denied, StatusCode::NOT_FOUND, "not_found").await;
    }
    json_error(
        hub.get(&agent_url)
            .bearer_auth(&rotating_token)
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    json_error(
        hub.get(&agent_url).send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    for inactive in [
        "UPDATE aw.agents SET lifecycle = 'stopped' WHERE agent_id = $1::uuid",
        "UPDATE aw.agents SET lifecycle = 'active',
             lifetime_ends_at = created_at + interval '1 microsecond'
         WHERE agent_id = $1::uuid",
    ] {
        sqlx::query(inactive)
            .bind(second_id)
            .execute(&admin)
            .await
            .unwrap();
        let denied = hub
            .get(&second_url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        json_error(denied, StatusCode::NOT_FOUND, "not_found").await;
    }
    sqlx::query("UPDATE aw.agents SET lifetime_ends_at = NULL WHERE agent_id = $1::uuid")
        .bind(second_id)
        .execute(&admin)
        .await
        .unwrap();
    // Sessions follow the single agent read: same rows, same not_found.
    let session_holder = |agent: String| {
        let request = hub
            .post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":agent,"authority":{"scopes":["agents.session"]},"expires_at":expires}));
        async move { json_ok(request.send().await.unwrap(), StatusCode::CREATED).await }
    };
    let holder = session_holder(agent_id.clone()).await;
    let other_holder = session_holder(second_id.to_owned()).await;
    let open = |agent: &str, holder: &Value| {
        let request = hub
            .post(&format!("{agents_url}/{agent}/sessions"))
            .bearer_auth(holder["token"].as_str().unwrap())
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(
                &json!({"negotiation":{"client_kind":"cli","client_version":"private-client",
                "versions":["1.0"],"capabilities":["claimed.capability"]}}),
            );
        async move { json_ok(request.send().await.unwrap(), StatusCode::CREATED).await }
    };
    let opened = [
        open(&agent_id, &holder).await,
        open(&agent_id, &holder).await,
    ];
    let foreign = open(second_id, &other_holder).await;
    let sessions_url = format!("{agent_url}/sessions");
    let read = |url: String| {
        let request = hub.get(&url).header("Cookie", &cookie);
        async move { request.send().await.unwrap() }
    };
    let first = json_ok(
        read(format!("{sessions_url}?limit=1")).await,
        StatusCode::OK,
    )
    .await;
    let next = first["next_cursor"].as_str().unwrap();
    let last = json_ok(
        read(format!("{sessions_url}?limit=1&page_cursor={next}")).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(last["next_cursor"], Value::Null);
    let mut seen = Vec::new();
    for page in [&first, &last] {
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        let item = &page["items"][0];
        let id = item["session_id"].as_str().unwrap();
        let single = json_ok(read(format!("{sessions_url}/{id}")).await, StatusCode::OK).await;
        assert_eq!(&single, item);
        // Nothing observes presence, and the reported manifest is never echoed.
        assert_eq!(
            item,
            &json!({"session_id":id,"agent_id":agent_id,"revision":"1","presence":"unknown",
                "lifecycle":"active","capabilities":opened[0]["capabilities"],
                "last_seen_at":item["last_seen_at"]})
        );
        seen.push(id.to_owned());
    }
    for session in &opened {
        assert!(seen.iter().any(|id| session["session_id"] == id.as_str()));
    }
    let own = json_ok(
        hub.get(&sessions_url)
            .bearer_auth(selfread)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(own["items"].as_array().unwrap().len(), 2);
    let foreign_id = foreign["session_id"].as_str().unwrap();
    for url in [
        format!("{sessions_url}/{foreign_id}"),
        format!("{sessions_url}/{}", Uuid::new_v4()),
        format!("{agents_url}/{}/sessions", Uuid::new_v4()),
        format!(
            "{agents_url}/{}/sessions",
            child["agent_id"].as_str().unwrap()
        ),
    ] {
        json_error(read(url).await, StatusCode::NOT_FOUND, "not_found").await;
    }
    for url in [
        format!("{second_url}/sessions"),
        format!("{second_url}/sessions/{foreign_id}"),
    ] {
        let denied = hub.get(&url).bearer_auth(selfread).send().await.unwrap();
        json_error(denied, StatusCode::NOT_FOUND, "not_found").await;
        let denied = hub.get(&url).header("Cookie", &member_cookie);
        json_error(
            denied.send().await.unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    for url in [sessions_url.clone(), format!("{sessions_url}/{}", seen[0])] {
        let denied = hub.get(&url).bearer_auth(&rotating_token);
        json_error(
            denied.send().await.unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
    }
    // A revoked credential stops the sessions it opened.
    let holder_id = holder["credential"]["credential_id"].as_str().unwrap();
    let revoked_holder = hub
        .post(&format!(
            "/v1/workspaces/{workspace_a}/credentials/{holder_id}/revoke"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "expected_revision": "1", "reason": "sessions" }))
        .send()
        .await
        .unwrap();
    json_ok(revoked_holder, StatusCode::OK).await;
    let stopped = json_ok(
        read(format!("{sessions_url}/{}", seen[0])).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(stopped["lifecycle"], "stopped");
    // So does the credential deadline, without waiting for any maintenance job.
    sqlx::query(
        "UPDATE aw.api_tokens SET expires_at = created_at + interval '1 microsecond'
         WHERE api_token_id = $1::uuid",
    )
    .bind(
        other_holder["credential"]["credential_id"]
            .as_str()
            .unwrap(),
    )
    .execute(&admin)
    .await
    .unwrap();
    let foreign_url = format!("{second_url}/sessions/{foreign_id}");
    let expired = json_ok(read(foreign_url.clone()).await, StatusCode::OK).await;
    assert_eq!(expired["lifecycle"], "expired");
    assert!(expired.get("ended_at").is_none());
    // A recorded end is reported, its internal reason is not.
    sqlx::query(
        "UPDATE aw.agent_sessions SET ended_at = created_at, end_reason = 'private-reason'
         WHERE session_id = $1::uuid",
    )
    .bind(foreign_id)
    .execute(&admin)
    .await
    .unwrap();
    let ended = json_ok(read(foreign_url).await, StatusCode::OK).await;
    assert_eq!(ended["lifecycle"], "stopped");
    assert!(ended["ended_at"].is_string());
    assert!(!ended.to_string().contains("private-reason"));
    // Direct child agents follow the parent's visibility and also require
    // direct-owner/self visibility on each returned child.
    let children_url = format!("{agent_url}/children");
    let first_child_id = child["agent_id"].as_str().unwrap().to_owned();
    let second_child = json_ok(
        hub.post(&children_url)
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "display_name": "Second child" }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let second_child_id = second_child["agent_id"].as_str().unwrap().to_owned();
    let grandchild = json_ok(
        hub.post(&format!("{agents_url}/{first_child_id}/children"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({ "display_name": "Grandchild" }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let grandchild_id = grandchild["agent_id"].as_str().unwrap().to_owned();
    let mut expected_children = [first_child_id.clone(), second_child_id.clone()];
    expected_children.sort();
    let child_page_1 = json_ok(
        read(format!("{children_url}?limit=1")).await,
        StatusCode::OK,
    )
    .await;
    let child_next = child_page_1["next_cursor"].as_str().unwrap();
    let child_page_2 = json_ok(
        read(format!("{children_url}?limit=1&page_cursor={child_next}")).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(child_page_2["next_cursor"], Value::Null);
    for (page, expected_id) in [
        (&child_page_1, &expected_children[0]),
        (&child_page_2, &expected_children[1]),
    ] {
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["agent_id"], expected_id.as_str());
        assert_eq!(items[0]["parent_agent_id"], agent_id.as_str());
        assert_eq!(items[0]["lifecycle"], "active");
        assert_eq!(items[0]["presence"], "unknown");
        assert_eq!(items[0]["work_state"], "unknown");
        assert_eq!(items[0]["availability"], "unknown");
        assert_eq!(items[0]["authority"], json!({ "scopes": [] }));
        assert_eq!(items[0]["capabilities"], json!([]));
    }
    // Invalid cursor and replaying under a different parent are rejected.
    json_error(
        read(format!(
            "{children_url}?limit=1&page_cursor=not-a-valid-cursor"
        ))
        .await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    json_error(
        read(format!(
            "{second_url}/children?limit=1&page_cursor={child_next}"
        ))
        .await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // Hidden parent, unknown parent, child-as-parent, and cross-workspace return 404.
    for (url, session) in [
        (children_url.clone(), &member_cookie),
        (format!("{agents_url}/{}/children", Uuid::new_v4()), &cookie),
        (format!("{agents_url}/{first_child_id}/children"), &cookie),
        (
            format!("/v1/workspaces/{workspace_b}/agents/{agent_id}/children"),
            &cookie,
        ),
    ] {
        let denied = hub
            .get(&url)
            .header("Cookie", session)
            .send()
            .await
            .unwrap();
        json_error(denied, StatusCode::NOT_FOUND, "not_found").await;
    }
    // Wrong-action token is forbidden; unauthenticated is 401.
    json_error(
        hub.get(&children_url)
            .bearer_auth(&rotating_token)
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    json_error(
        hub.get(&children_url).send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    // The parent agent itself satisfies self-read on the parent, but direct-owner/self
    // visibility does not disclose its child agents.
    let self_children = json_ok(
        hub.get(&children_url)
            .bearer_auth(selfread)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(self_children["items"], json!([]));
    assert_eq!(self_children["next_cursor"], Value::Null);
    // A visible parent's child owned by another principal is excluded (grandchild already excluded).
    let (other_owner, original_owner): (Uuid, Uuid) = (
        sqlx::query_scalar(
            "SELECT principal_id FROM aw.principals
             WHERE workspace_id = $1::uuid AND kind = 'human' AND principal_id <> (
                 SELECT owner_principal_id FROM aw.principals WHERE principal_id = $2::uuid
             ) LIMIT 1",
        )
        .bind(&workspace_a)
        .bind(&second_child_id)
        .fetch_one(&admin)
        .await
        .unwrap(),
        sqlx::query_scalar(
            "SELECT owner_principal_id FROM aw.principals WHERE principal_id = $1::uuid",
        )
        .bind(&second_child_id)
        .fetch_one(&admin)
        .await
        .unwrap(),
    );
    sqlx::query("UPDATE aw.principals SET owner_principal_id = $1 WHERE principal_id = $2::uuid")
        .bind(other_owner)
        .bind(&second_child_id)
        .execute(&admin)
        .await
        .unwrap();
    let filtered = json_ok(read(children_url.clone()).await, StatusCode::OK).await;
    let filtered_ids: Vec<&str> = filtered["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["agent_id"].as_str().unwrap())
        .collect();
    assert_eq!(filtered_ids, vec![first_child_id.as_str()]);
    assert!(!filtered_ids.contains(&second_child_id.as_str()));
    assert!(!filtered_ids.contains(&grandchild_id.as_str()));
    sqlx::query("UPDATE aw.principals SET owner_principal_id = $1 WHERE principal_id = $2::uuid")
        .bind(original_owner)
        .bind(&second_child_id)
        .execute(&admin)
        .await
        .unwrap();
    // Inserted directly: the archived group and the fixed IDs have no write route.
    let groups_url = format!("/v1/workspaces/{workspace_a}/groups");
    let other_groups_url = format!("/v1/workspaces/{workspace_b}/groups");
    let mut group_ids = [Uuid::new_v4(), Uuid::new_v4()];
    group_ids.sort();
    let archived_group = Uuid::new_v4();
    let other_group = Uuid::new_v4();
    for (workspace, group, name, archived) in [
        (&workspace_a, group_ids[0], "first", false),
        (&workspace_a, group_ids[1], "second", false),
        (&workspace_a, archived_group, "archived", true),
        (&workspace_b, other_group, "elsewhere", false),
    ] {
        sqlx::query(
            "INSERT INTO aw.workspace_groups (workspace_id, group_id, name, archived_at)
             VALUES ($1::uuid, $2, $3, CASE WHEN $4 THEN clock_timestamp() END)",
        )
        .bind(workspace.as_str())
        .bind(group)
        .bind(name)
        .bind(archived)
        .execute(&admin)
        .await
        .unwrap();
    }
    // Membership exists but is not projected.
    sqlx::query(
        "INSERT INTO aw.workspace_group_members (workspace_id, group_id, principal_id, added_at)
         VALUES ($1::uuid, $2, $3::uuid, clock_timestamp())",
    )
    .bind(workspace_a.as_str())
    .bind(group_ids[0])
    .bind(agent_id.as_str())
    .execute(&admin)
    .await
    .unwrap();
    let first = json_ok(read(format!("{groups_url}?limit=1")).await, StatusCode::OK).await;
    assert_eq!(
        first["items"],
        json!([{"group_id":group_ids[0],"name":"first","revision":"1"}])
    );
    let next = first["next_cursor"].as_str().unwrap();
    let last = json_ok(
        read(format!("{groups_url}?limit=1&page_cursor={next}")).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        last,
        json!({"items":[{"group_id":group_ids[1],"name":"second","revision":"1"}],
            "next_cursor":null})
    );
    // A bearer with workspace.read and an ordinary member see the same rows.
    for request in [
        hub.get(&groups_url).bearer_auth(&rotating_token),
        hub.get(&groups_url).header("Cookie", &member_cookie),
    ] {
        let listed = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
        assert_eq!(listed["items"].as_array().unwrap().len(), 2);
    }
    let denied = hub.get(&groups_url).bearer_auth(selfread);
    json_error(
        denied.send().await.unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    for request in [
        hub.get(&other_groups_url).bearer_auth(&rotating_token),
        hub.get(&other_groups_url).header("Cookie", &member_cookie),
    ] {
        json_error(
            request.send().await.unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    for query in [
        "limit=0",
        "limit=201",
        "limit=",
        "limit=1&limit=1",
        "project_id=00000000-0000-4000-8000-000000000000",
    ] {
        json_error(
            read(format!("{groups_url}?{query}")).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }
    json_error(
        read(format!("{groups_url}?page_cursor=not-a-real-cursor")).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // Inserted directly: integration registration has no write route yet.
    let integrations_url = format!("/v1/workspaces/{workspace_a}/integrations");
    let other_integrations_url = format!("/v1/workspaces/{workspace_b}/integrations");
    let empty_response = read(integrations_url.clone()).await;
    assert_eq!(empty_response.status(), StatusCode::OK);
    assert_eq!(
        empty_response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(empty_response.headers().get("x-request-id").is_some());
    assert!(empty_response.headers().get("x-aw-version").is_some());
    let empty_body: Value = empty_response.json().await.unwrap();
    assert_eq!(empty_body, json!({"items": [], "next_cursor": null}));
    let mut integration_ids = [Uuid::new_v4(), Uuid::new_v4()];
    integration_ids.sort();
    let other_integration = Uuid::new_v4();
    let valid_manifest = json!({
        "selected_version": "1.0",
        "capabilities": {
            "runner.exec": {
                "status": "available",
                "permitted": true
            }
        },
        "deployment_incarnation": INCARNATION,
    });
    sqlx::query(
        "INSERT INTO aw.integrations (
            workspace_id, integration_id, managed_by_principal_id, name, kind, status,
            client_version, capability_manifest, revision, created_at, last_seen_at, status_reason
         ) VALUES ($1::uuid, $2, $3::uuid, 'minimal-runner', 'runner', 'unknown',
                   NULL, '{}'::jsonb, 1, clock_timestamp(), NULL, NULL)",
    )
    .bind(workspace_a.as_str())
    .bind(integration_ids[0])
    .bind(agent_id.as_str())
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.integrations (
            workspace_id, integration_id, managed_by_principal_id, name, kind, status,
            client_version, capability_manifest, revision, created_at, last_seen_at, status_reason
         ) VALUES ($1::uuid, $2, $3::uuid, 'full-adapter', 'adapter', 'degraded',
                   '0.4.1', $4::jsonb, 2, clock_timestamp() - interval '1 minute',
                   clock_timestamp(), 'heartbeat timeout')",
    )
    .bind(workspace_a.as_str())
    .bind(integration_ids[1])
    .bind(agent_id.as_str())
    .bind(valid_manifest.to_string())
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO aw.integrations (
            workspace_id, integration_id, managed_by_principal_id, name, kind, status,
            capability_manifest, revision, created_at
         ) VALUES ($1::uuid, $2, (SELECT principal_id FROM aw.principals WHERE workspace_id = $1::uuid LIMIT 1),
                   'other-ws-connector', 'git_connector', 'active', '{}'::jsonb, 1, clock_timestamp())",
    )
    .bind(workspace_b.as_str())
    .bind(other_integration)
    .execute(&admin)
    .await
    .unwrap();
    let int_first = json_ok(
        read(format!("{integrations_url}?limit=1")).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(int_first["items"].as_array().unwrap().len(), 1);
    let first_item = &int_first["items"][0];
    assert_eq!(first_item["integration_id"], json!(integration_ids[0]));
    assert_eq!(first_item["name"], "minimal-runner");
    assert_eq!(first_item["revision"], "1");
    assert_eq!(first_item["kind"], "runner");
    assert_eq!(first_item["status"], "unknown");
    assert_eq!(
        first_item["capabilities"],
        json!({
            "selected_version": "1.0",
            "capabilities": {},
            "deployment_incarnation": INCARNATION,
        })
    );
    assert!(first_item.get("version").is_none());
    assert!(first_item.get("last_seen_at").is_none());
    assert!(first_item.get("reason").is_none());
    assert!(first_item.get("managed_by_principal_id").is_none());
    let int_next = int_first["next_cursor"].as_str().unwrap();
    let int_last = json_ok(
        read(format!("{integrations_url}?limit=1&page_cursor={int_next}")).await,
        StatusCode::OK,
    )
    .await;
    assert!(int_last["next_cursor"].is_null());
    let second_item = &int_last["items"][0];
    assert_eq!(second_item["integration_id"], json!(integration_ids[1]));
    assert_eq!(second_item["name"], "full-adapter");
    assert_eq!(second_item["revision"], "2");
    assert_eq!(second_item["kind"], "adapter");
    assert_eq!(second_item["status"], "degraded");
    assert_eq!(second_item["version"], "0.4.1");
    assert!(second_item["last_seen_at"].is_string());
    assert_eq!(second_item["reason"], "heartbeat timeout");
    assert_eq!(second_item["capabilities"], valid_manifest);
    assert!(second_item.get("managed_by_principal_id").is_none());
    let tampered = format!(
        "{}{}",
        &int_next[..int_next.len() - 1],
        if int_next.ends_with('0') { "1" } else { "0" }
    );
    json_error(
        read(format!("{integrations_url}?limit=1&page_cursor={tampered}")).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    for request in [
        hub.get(&integrations_url).bearer_auth(&rotating_token),
        hub.get(&integrations_url).header("Cookie", &member_cookie),
    ] {
        let listed = json_ok(request.send().await.unwrap(), StatusCode::OK).await;
        assert_eq!(listed["items"].as_array().unwrap().len(), 2);
    }
    json_error(
        hub.get(&integrations_url).send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    json_error(
        hub.get(&integrations_url)
            .bearer_auth(selfread)
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    for request in [
        hub.get(&other_integrations_url)
            .bearer_auth(&rotating_token),
        hub.get(&other_integrations_url)
            .header("Cookie", &member_cookie),
    ] {
        json_error(
            request.send().await.unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    for query in [
        "limit=0",
        "limit=201",
        "limit=",
        "limit=1&limit=1",
        "project_id=00000000-0000-4000-8000-000000000000",
    ] {
        json_error(
            read(format!("{integrations_url}?{query}")).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }
    json_error(
        read(format!("{integrations_url}?page_cursor=not-a-real-cursor")).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // Inserted directly, since `subscribe` refuses the rows that the list has to omit.
    let subscriptions_url = format!("/v1/workspaces/{workspace_a}/subscriptions");
    let open_project = Uuid::new_v4();
    let closed_project = Uuid::new_v4();
    for (id, visibility) in [(open_project, "workspace"), (closed_project, "restricted")] {
        sqlx::query(
            "INSERT INTO aw.projects (workspace_id,project_id,name,visibility,policy,created_at)
             VALUES ($1::uuid,$2,'subscribed',$3,'{}',clock_timestamp())",
        )
        .bind(workspace_a.as_str())
        .bind(id)
        .bind(visibility)
        .execute(&admin)
        .await
        .unwrap();
    }
    let open_task = Uuid::new_v4();
    let closed_task = Uuid::new_v4();
    let scoped_task = Uuid::new_v4();
    for (id, project, scope) in [
        (open_task, open_project, json!({})),
        (closed_task, closed_project, json!({})),
        (scoped_task, open_project, json!({"restricted":true})),
    ] {
        sqlx::query(
            "INSERT INTO aw.tasks (workspace_id,task_id,project_id,created_by_principal_id,title,
                                   state,task_scope,created_at,updated_at)
             VALUES ($1::uuid,$2,$3,$4::uuid,'subscribed','todo',$5,now(),now())",
        )
        .bind(workspace_a.as_str())
        .bind(id)
        .bind(project)
        .bind(owner_principal.as_str())
        .bind(scope)
        .execute(&admin)
        .await
        .unwrap();
    }
    let unsupported_target = Uuid::new_v4();
    let workspace_target = Uuid::parse_str(&workspace_a).unwrap();
    for (id, kind, project) in [
        (workspace_target, "workspace", None),
        (open_project, "project", Some(open_project)),
        (closed_project, "project", Some(closed_project)),
        (open_task, "task", Some(open_project)),
        (closed_task, "task", Some(closed_project)),
        (scoped_task, "task", Some(open_project)),
        (unsupported_target, "artifact", None),
    ] {
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id,object_id,object_type,project_id)
             VALUES ($1::uuid,$2,$3,$4)",
        )
        .bind(workspace_a.as_str())
        .bind(id)
        .bind(kind)
        .bind(project)
        .execute(&admin)
        .await
        .unwrap();
    }
    // (subscriber, ended, targets as (kind, id, stored project, path filter)).
    // Ordinals fix the ID order, so hidden rows sit before and between visible ones.
    type Target = (&'static str, Uuid, Option<Uuid>, bool);
    let member = member_principal.as_str();
    let subscriptions: [(u128, &str, bool, Vec<Target>); 13] = [
        (
            1,
            member,
            false,
            vec![("project", closed_project, None, false)],
        ),
        (
            2,
            member,
            false,
            vec![("workspace", workspace_target, None, false)],
        ),
        (3, member, false, vec![("task", closed_task, None, false)]),
        (
            4,
            member,
            false,
            vec![
                ("task", open_task, None, false),
                ("project", closed_project, None, false),
            ],
        ),
        (5, member, false, vec![("task", scoped_task, None, false)]),
        (
            6,
            member,
            false,
            vec![("artifact", unsupported_target, None, false)],
        ),
        (7, member, false, vec![("task", open_task, None, true)]),
        (
            8,
            member,
            false,
            vec![("task", open_task, Some(closed_project), false)],
        ),
        (
            9,
            member,
            true,
            vec![("project", open_project, None, false)],
        ),
        (
            10,
            &owner_principal,
            false,
            vec![("project", open_project, None, false)],
        ),
        (
            11,
            member,
            false,
            vec![
                ("task", open_task, Some(open_project), false),
                ("project", open_project, None, false),
            ],
        ),
        (12, member, false, vec![]),
        (
            13,
            &owner_principal,
            false,
            vec![("task", open_task, None, false)],
        ),
    ];
    for (ordinal, subscriber, ended, targets) in &subscriptions {
        let id = Uuid::from_u128(*ordinal);
        sqlx::query(
            "INSERT INTO aw.subscriptions (workspace_id,subscription_id,subscriber_principal_id,
                                           event_scope,created_at,ended_at)
             VALUES ($1::uuid,$2,$3::uuid,'selected',now(),CASE WHEN $4 THEN now() END)",
        )
        .bind(workspace_a.as_str())
        .bind(id)
        .bind(subscriber)
        .bind(ended)
        .execute(&admin)
        .await
        .unwrap();
        for (kind, target, project, filtered) in targets {
            sqlx::query(
                "INSERT INTO aw.subscription_targets (workspace_id,subscription_id,target_type,
                                                      target_id,project_id,path_filter)
                 VALUES ($1::uuid,$2,$3,$4,$5,CASE WHEN $6 THEN '{}'::jsonb END)",
            )
            .bind(workspace_a.as_str())
            .bind(id)
            .bind(kind)
            .bind(target)
            .bind(project)
            .bind(filtered)
            .execute(&admin)
            .await
            .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO aw.subscription_event_types (workspace_id,subscription_id,event_type)
         VALUES ($1::uuid,$2,'task.changed'), ($1::uuid,$2,'message.created')",
    )
    .bind(workspace_a.as_str())
    .bind(Uuid::from_u128(11))
    .execute(&admin)
    .await
    .unwrap();
    let ids = |page: &Value| -> Vec<u128> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                Uuid::parse_str(item["subscription_id"].as_str().unwrap())
                    .unwrap()
                    .as_u128()
            })
            .collect()
    };
    let subscribed = |query: &str, session: &str| {
        let request = hub
            .get(&format!("{subscriptions_url}{query}"))
            .header("Cookie", session);
        async move { request.send().await.unwrap() }
    };
    let all = json_ok(subscribed("", &member_cookie).await, StatusCode::OK).await;
    assert_eq!(ids(&all), [2, 11, 12]);
    let mut targets = vec![
        json!({"kind":"project","id":open_project}),
        json!({"kind":"task","id":open_task,"project_id":open_project}),
    ];
    assert_eq!(
        all["items"][1],
        json!({"subscription_id":Uuid::from_u128(11),"revision":"1","event_scope":"selected",
            "targets":targets,"event_types":["message.created","task.changed"]})
    );
    targets.clear();
    assert_eq!(all["items"][2]["targets"], Value::Array(targets));
    let owned = json_ok(subscribed("", &cookie).await, StatusCode::OK).await;
    assert_eq!(ids(&owned), [10, 13]);
    // Hidden rows are filtered before the limit.
    let mut cursor = String::new();
    let mut walked = Vec::new();
    let mut first_cursor = String::new();
    loop {
        let page = json_ok(
            subscribed(&format!("?limit=1{cursor}"), &member_cookie).await,
            StatusCode::OK,
        )
        .await;
        walked.extend(ids(&page));
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        if first_cursor.is_empty() {
            first_cursor = next.to_owned();
        }
        cursor = format!("&page_cursor={next}");
    }
    assert_eq!(walked, [2, 11, 12]);
    json_error(
        subscribed(&format!("?limit=1&page_cursor={first_cursor}"), &cookie).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // A grant reveals the restricted targets and retires the earlier cursor.
    sqlx::query(
        "INSERT INTO aw.project_grants (workspace_id,grant_id,project_id,principal_id,
                                        granted_by_principal_id,permission_scope,created_at)
         VALUES ($1::uuid,$2,$3,$4::uuid,$5::uuid,$6,now())",
    )
    .bind(workspace_a.as_str())
    .bind(Uuid::new_v4())
    .bind(closed_project)
    .bind(member)
    .bind(owner_principal.as_str())
    .bind(json!({"scopes":["projects.read","tasks.read"]}))
    .execute(&admin)
    .await
    .unwrap();
    json_error(
        subscribed(
            &format!("?limit=1&page_cursor={first_cursor}"),
            &member_cookie,
        )
        .await,
        StatusCode::CONFLICT,
        "scope_changed",
    )
    .await;
    let granted = json_ok(subscribed("", &member_cookie).await, StatusCode::OK).await;
    assert_eq!(ids(&granted), [1, 2, 3, 4, 11, 12]);
    // A bearer ceiling narrows the targets; without events.read there is no list.
    let narrow = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":owner_principal,
                "authority":{"scopes":["events.read","tasks.read"]},"expires_at":expires}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let narrow = narrow["token"].as_str().unwrap();
    let narrowed = json_ok(
        hub.get(&subscriptions_url)
            .bearer_auth(narrow)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(ids(&narrowed), [13]);
    for token in [selfread, &rotating_token] {
        json_error(
            hub.get(&subscriptions_url)
                .bearer_auth(token)
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
    }
    json_error(
        hub.get(&format!("/v1/workspaces/{workspace_b}/subscriptions"))
            .bearer_auth(narrow)
            .send()
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    for query in [
        "?limit=0",
        "?limit=201",
        "?limit=1&limit=1",
        "?project_id=00000000-0000-4000-8000-000000000000",
    ] {
        json_error(
            subscribed(query, &member_cookie).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }
    json_error(
        subscribed("?page_cursor=not-a-real-cursor", &member_cookie).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;

    // Historical rows stay inserted so list and get keep covering stored audiences.
    let messages_url = format!("/v1/workspaces/{workspace_a}/messages");
    let message = |ordinal: u128| Uuid::from_u128(0x5000 + ordinal);
    // The member stayed in `current`, left `left` and joined `late` after its send.
    let current = Uuid::from_u128(0x6001);
    let left = Uuid::from_u128(0x6002);
    let late = Uuid::from_u128(0x6003);
    for (group, joined) in [(current, true), (left, false), (late, true)] {
        sqlx::query(
            "INSERT INTO aw.workspace_groups (workspace_id,group_id,name)
             VALUES ($1::uuid,$2,$2::text)",
        )
        .bind(workspace_a.as_str())
        .bind(group)
        .execute(&admin)
        .await
        .unwrap();
        if joined {
            sqlx::query(
                "INSERT INTO aw.workspace_group_members (workspace_id,group_id,principal_id,added_at)
                 VALUES ($1::uuid,$2,$3::uuid,now())",
            )
            .bind(workspace_a.as_str())
            .bind(group)
            .bind(member)
            .execute(&admin)
            .await
            .unwrap();
        }
    }
    // (ordinal, author, project, task, parent, addressed). The second of
    // creation is the ordinal, except that 2 ties with 1.
    type Row<'a> = (
        u128,
        &'a str,
        Option<Uuid>,
        Option<Uuid>,
        Option<u128>,
        bool,
    );
    let owner = owner_principal.as_str();
    let rows: [Row<'_>; 18] = [
        (1, owner, None, None, None, false),
        (2, owner, Some(open_project), None, None, false),
        (3, owner, Some(closed_project), None, None, false),
        (4, owner, Some(open_project), Some(open_task), None, false),
        (5, owner, Some(open_project), Some(scoped_task), None, false),
        (6, owner, None, None, None, false),
        (7, owner, None, None, None, false),
        (8, owner, None, None, None, false),
        (9, owner, None, None, Some(7), false),
        (10, owner, None, None, Some(1), false),
        (11, owner, None, None, None, false),
        (12, owner, None, None, None, true),
        (13, owner, None, None, None, true),
        (14, owner, None, None, None, true),
        (15, owner, None, None, None, true),
        (16, owner, None, None, None, true),
        (17, member, None, None, None, true),
        (18, member, None, None, None, true),
    ];
    for (ordinal, author, project, task, parent, addressed) in rows {
        let second = if ordinal == 2 { 1 } else { ordinal };
        sqlx::query(
            "INSERT INTO aw.messages (workspace_id,message_id,project_id,task_id,author_principal_id,
                                      parent_message_id,audience,kind,body,created_at,redacted_at)
             VALUES ($1::uuid,$2,$3,$4,$5::uuid,$6,$7,'text','hello',
                     $8::timestamptz, CASE WHEN $9 THEN now() END)",
        )
        .bind(workspace_a.as_str())
        .bind(message(ordinal))
        .bind(project)
        .bind(task)
        .bind(author)
        .bind(parent.map(message))
        .bind(if addressed { "addressed" } else { "scope" })
        .bind(format!("2026-01-01T00:00:{second:02}Z"))
        .bind(ordinal == 11)
        .execute(&admin)
        .await
        .unwrap();
    }
    for (ordinal, recipient) in [(12, owner), (13, owner), (13, member), (17, owner)] {
        sqlx::query(
            "INSERT INTO aw.message_recipients (workspace_id,message_id,recipient_principal_id)
             VALUES ($1::uuid,$2,$3::uuid)",
        )
        .bind(workspace_a.as_str())
        .bind(message(ordinal))
        .bind(recipient)
        .execute(&admin)
        .await
        .unwrap();
    }
    for (ordinal, group, snapshot) in [
        (14, current, member),
        (15, left, member),
        (16, late, owner),
        (18, left, owner),
    ] {
        sqlx::query(
            "INSERT INTO aw.message_recipient_groups (workspace_id,message_id,group_id)
             VALUES ($1::uuid,$2,$3)",
        )
        .bind(workspace_a.as_str())
        .bind(message(ordinal))
        .bind(group)
        .execute(&admin)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO aw.message_group_recipient_snapshots
                 (workspace_id,message_id,group_id,recipient_principal_id)
             VALUES ($1::uuid,$2,$3,$4::uuid)",
        )
        .bind(workspace_a.as_str())
        .bind(message(ordinal))
        .bind(group)
        .bind(snapshot)
        .execute(&admin)
        .await
        .unwrap();
    }
    for (ordinal, table, kind, target) in [
        (6, "message_links", "task", open_task),
        (6, "message_mentions", "project", open_project),
        (7, "message_links", "task", scoped_task),
        (8, "message_mentions", "artifact", unsupported_target),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO aw.{table} (workspace_id,message_id,target_type,target_id)
             VALUES ($1::uuid,$2,$3,$4)"
        )))
        .bind(workspace_a.as_str())
        .bind(message(ordinal))
        .bind(kind)
        .bind(target)
        .execute(&admin)
        .await
        .unwrap();
    }
    let message_ids = |page: &Value| -> Vec<u128> {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                Uuid::parse_str(item["message_id"].as_str().unwrap())
                    .unwrap()
                    .as_u128()
                    - 0x5000
            })
            .collect()
    };
    let history = |suffix: String, session: &str| {
        let request = hub
            .get(&format!("{messages_url}{suffix}"))
            .header("Cookie", session);
        async move { request.send().await.unwrap() }
    };
    let single = |ordinal: u128| format!("/{}", message(ordinal));
    let visible = [18, 17, 14, 13, 10, 6, 4, 1, 2];
    let all = json_ok(history(String::new(), &member_cookie).await, StatusCode::OK).await;
    assert_eq!(message_ids(&all), visible);
    assert_eq!(all["next_cursor"], Value::Null);
    for ordinal in 1..=19 {
        let response = history(single(ordinal), &member_cookie).await;
        if visible.contains(&ordinal) {
            let item = json_ok(response, StatusCode::OK).await;
            let listed = visible.iter().position(|id| *id == ordinal).unwrap();
            assert_eq!(item, all["items"][listed]);
        } else {
            // 19 is unknown; hidden messages answer the same way.
            json_error(response, StatusCode::NOT_FOUND, "not_found").await;
        }
    }
    let author = json!({"principal_id":owner_principal,"kind":"human"});
    assert_eq!(
        json_ok(history(single(6), &member_cookie).await, StatusCode::OK).await,
        json!({"message_id":message(6),"scope":{"kind":"workspace"},"kind":"text","body":"hello",
            "created_at":"2026-01-01T00:00:06.000000Z","author":author,
            "mentions":[{"kind":"project","id":open_project}],
            "related":[{"kind":"task","id":open_task}]})
    );
    assert_eq!(all["items"][4]["reply_to_id"], json!(message(1)));
    assert_eq!(
        all["items"][6]["scope"],
        json!({"kind":"task","project_id":open_project,"task_id":open_task})
    );
    // A recipient sees only their own route to the message; the author sees all.
    assert_eq!(
        all["items"][3]["scope"],
        json!({"kind":"direct","recipient_ids":[member]})
    );
    assert_eq!(
        all["items"][2]["scope"],
        json!({"kind":"direct","group_ids":[current]})
    );
    assert_eq!(
        all["items"][0]["scope"],
        json!({"kind":"direct","group_ids":[left]})
    );
    let as_author = json_ok(history(single(13), &cookie).await, StatusCode::OK).await;
    let mut both = [owner, member];
    both.sort_unstable();
    assert_eq!(as_author["scope"]["recipient_ids"], json!(both));
    // Hidden rows are filtered before the limit, in both directions.
    for (sort, expected) in [
        ("default", visible.to_vec()),
        ("oldest", vec![1, 2, 4, 6, 10, 13, 14, 17, 18]),
    ] {
        let mut walked = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = json_ok(
                history(format!("?limit=1&sort={sort}{cursor}"), &member_cookie).await,
                StatusCode::OK,
            )
            .await;
            walked.extend(message_ids(&page));
            let Some(next) = page["next_cursor"].as_str() else {
                break;
            };
            cursor = format!("&page_cursor={next}");
        }
        assert_eq!(walked, expected);
    }
    for (query, expected) in [
        (format!("?project_id={open_project}"), vec![4, 2]),
        (format!("?task_id={open_task}"), vec![4]),
        (
            "?after=2026-01-01T00:00:06Z&before=2026-01-01T00%3A00%3A13Z".to_owned(),
            vec![10, 6],
        ),
    ] {
        let page = json_ok(history(query, &member_cookie).await, StatusCode::OK).await;
        assert_eq!(message_ids(&page), expected);
    }
    for query in [
        format!("?project_id={closed_project}"),
        format!("?task_id={scoped_task}"),
        format!("?project_id={closed_project}&task_id={open_task}"),
    ] {
        json_error(
            history(query, &member_cookie).await,
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    for query in [
        "?limit=0",
        "?limit=201",
        "?limit=1&limit=1",
        "?sort=newest",
        "?project_id=nope",
        "?before=2026-01-01",
        "?after=2026-01-01T00:00:00%2B00:00",
        "?status=done",
        "/not-an-id",
    ] {
        json_error(
            history(query.to_owned(), &member_cookie).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }
    json_error(
        history(format!("{}?limit=1", single(1)), &member_cookie).await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    json_error(
        history("?page_cursor=not-a-real-cursor".to_owned(), &member_cookie).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // Leaving a group hides its messages and retires the earlier cursor.
    let first = json_ok(
        history("?limit=1".to_owned(), &member_cookie).await,
        StatusCode::OK,
    )
    .await;
    let first = first["next_cursor"].as_str().unwrap();
    sqlx::query(
        "DELETE FROM aw.workspace_group_members
         WHERE workspace_id=$1::uuid AND group_id=$2 AND principal_id=$3::uuid",
    )
    .bind(workspace_a.as_str())
    .bind(current)
    .bind(member)
    .execute(&admin)
    .await
    .unwrap();
    json_error(
        history(format!("?limit=1&page_cursor={first}"), &member_cookie).await,
        StatusCode::CONFLICT,
        "scope_changed",
    )
    .await;
    json_error(
        history(single(14), &member_cookie).await,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    // A workspace message also needs workspace.read; without messages.read there
    // is no history at all.
    let reader = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":owner_principal,
                "authority":{"scopes":["messages.read"]},"expires_at":expires}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let reader = reader["token"].as_str().unwrap();
    let bearer = |url: String, token: &str| {
        let request = hub.get(&url).bearer_auth(token);
        async move { request.send().await.unwrap() }
    };
    let narrowed = json_ok(bearer(messages_url.clone(), reader).await, StatusCode::OK).await;
    assert!(message_ids(&narrowed).contains(&12));
    assert!(!message_ids(&narrowed).contains(&1));
    json_error(
        bearer(format!("{messages_url}{}", single(1)), reader).await,
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    for url in [messages_url.clone(), format!("{messages_url}{}", single(1))] {
        json_error(
            bearer(url, narrow).await,
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
    }
    for suffix in [String::new(), single(1)] {
        json_error(
            bearer(
                format!("/v1/workspaces/{workspace_b}/messages{suffix}"),
                reader,
            )
            .await,
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }

    let send = |session: &str, csrf: &str, key: Uuid, body: Value| {
        hub.post(&messages_url)
            .header("Origin", ORIGIN)
            .header("Cookie", session)
            .header("X-AW-CSRF", csrf)
            .header("Idempotency-Key", key.to_string())
            .json(&body)
    };
    let workspace_key = Uuid::new_v4();
    let workspace_body = json!({
        "scope": {"kind": "workspace"},
        "kind": "text",
        "body": "workspace hello"
    });
    let sent = json_ok(
        send(&cookie, &csrf, workspace_key, workspace_body.clone())
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(sent["scope"]["kind"], "workspace");
    assert_eq!(sent["body"], "workspace hello");
    let sent_id = sent["message_id"].as_str().unwrap().to_owned();
    json_ok(
        history(format!("/{sent_id}"), &member_cookie).await,
        StatusCode::OK,
    )
    .await;
    let replayed = send(&cookie, &csrf, workspace_key, workspace_body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        replayed
            .headers()
            .get("idempotent-replay")
            .and_then(|value| value.to_str().ok()),
        Some("true")
    );
    let replayed = json_ok(replayed, StatusCode::CREATED).await;
    assert_eq!(replayed["message_id"], sent_id);
    json_error(
        send(
            &cookie,
            &csrf,
            workspace_key,
            json!({"scope":{"kind":"workspace"},"kind":"text","body":"other"}),
        )
        .send()
        .await
        .unwrap(),
        StatusCode::CONFLICT,
        "idempotency_conflict",
    )
    .await;
    json_ok(
        send(
            &member_cookie,
            &member_csrf,
            Uuid::new_v4(),
            json!({
                "scope": {"kind": "project", "project_id": open_project},
                "kind": "text",
                "body": "project hello",
                "mentions": [{"kind": "task", "id": open_task, "project_id": open_project}]
            }),
        )
        .send()
        .await
        .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let direct = json_ok(
        send(
            &cookie,
            &csrf,
            Uuid::new_v4(),
            json!({
                "scope": {"kind": "direct", "recipient_ids": [member_principal]},
                "kind": "request",
                "body": "please review"
            }),
        )
        .send()
        .await
        .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    json_ok(
        history(
            format!("/{}", direct["message_id"].as_str().unwrap()),
            &member_cookie,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    json_error(
        send(
            &cookie,
            &csrf,
            Uuid::new_v4(),
            json!({
                "scope": {"kind": "direct", "recipient_ids": [Uuid::new_v4()]},
                "kind": "text",
                "body": "nobody"
            }),
        )
        .send()
        .await
        .unwrap(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_reference",
    )
    .await;
    json_error(
        send(
            &member_cookie,
            &member_csrf,
            Uuid::new_v4(),
            json!({
                "scope": {"kind": "project", "project_id": closed_project},
                "kind": "text",
                "body": "hidden project"
            }),
        )
        .send()
        .await
        .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    let closed_task = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/tasks"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({
                "project_id": closed_project,
                "title": "Hidden task",
                "description": "restricted",
                "priority": 0,
                "acceptance_criteria": ["concealed"]
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let closed_task_id = closed_task["task_id"].as_str().unwrap();
    for named_project in [open_project, closed_project] {
        json_error(
            send(
                &member_cookie,
                &member_csrf,
                Uuid::new_v4(),
                json!({
                    "scope": {
                        "kind": "task",
                        "project_id": named_project,
                        "task_id": closed_task_id
                    },
                    "kind": "text",
                    "body": "probe restricted task"
                }),
            )
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    let writer = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({"principal_id":owner_principal,
                "authority":{"scopes":["messages.read"]},"expires_at":expires}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    json_error(
        hub.post(&messages_url)
            .bearer_auth(writer["token"].as_str().unwrap())
            .header("Idempotency-Key", Uuid::new_v4().to_string())
            .json(&json!({"scope":{"kind":"workspace"},"kind":"text","body":"no write"}))
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;

    // Credential metadata: the caller's own and directly owned agents' only.
    let credentials_url = format!("/v1/workspaces/{workspace_a}/credentials");
    let member_agent = hub
        .post(&agents_url)
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .json(&json!({"display_name":"Member agent"}))
        .send()
        .await
        .unwrap();
    let member_agent = json_ok(member_agent, StatusCode::CREATED).await["agent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let issue = |principal: &str, session: &str, proof: &str, scope: &str| {
        let request = hub
            .post(&credentials_url)
            .header("Origin", ORIGIN)
            .header("Cookie", session)
            .header("X-AW-CSRF", proof)
            .json(
                &json!({"principal_id":principal,"authority":{"scopes":[scope]},
                "expires_at":expires}),
            );
        async move { json_ok(request.send().await.unwrap(), StatusCode::CREATED).await }
    };
    let member_agent_issued = issue(
        &member_agent,
        &member_cookie,
        &member_csrf,
        "agents.session",
    )
    .await;
    let managing = [
        issue(&owner_principal, &cookie, &csrf, "credentials.manage").await,
        issue(&agent_id, &cookie, &csrf, "credentials.manage").await,
    ];
    let list = |url: String, session: &str| {
        let request = hub.get(&url).header("Cookie", session);
        async move { request.send().await.unwrap() }
    };
    let listed = list(credentials_url.clone(), &member_cookie).await;
    assert_eq!(listed.headers()["cache-control"], "no-store");
    let member_list = json_ok(listed, StatusCode::OK).await;
    let member_items = member_list["items"].as_array().unwrap();
    assert_eq!(member_items.len(), 2);
    assert_eq!(member_list["next_cursor"], Value::Null);
    assert!(member_items.contains(&member_agent_issued["credential"]));
    assert!(
        member_items
            .iter()
            .any(|item| item["principal_id"] == member_principal.as_str()
                && item["authority"] == json!({"scopes":["workspace.read"]})
                && item["revision"] == "1"
                && item["status"] == "active")
    );
    // Workspace ownership widens nothing: exactly self and directly owned agents.
    let owner_list = json_ok(
        list(format!("{credentials_url}?limit=200"), &cookie).await,
        StatusCode::OK,
    )
    .await;
    let owner_items = owner_list["items"].as_array().unwrap();
    let mut owned: Vec<String> = sqlx::query_scalar(
        "SELECT api_token_id::text FROM aw.api_tokens
         WHERE workspace_id = $1::uuid AND principal_id = ANY($2::text[]::uuid[])",
    )
    .bind(workspace_a.as_str())
    .bind(vec![
        owner_principal.clone(),
        agent_id.clone(),
        second_id.to_owned(),
    ])
    .fetch_all(&admin)
    .await
    .unwrap();
    owned.sort();
    let shown: Vec<&str> = owner_items
        .iter()
        .map(|item| item["credential_id"].as_str().unwrap())
        .collect();
    assert_eq!(shown, owned);
    for item in member_items {
        assert!(
            !owner_list
                .to_string()
                .contains(item["credential_id"].as_str().unwrap())
        );
    }
    let status_of = |credential: &Value| {
        let id = &credential["credential"]["credential_id"];
        let item = owner_items
            .iter()
            .find(|item| &item["credential_id"] == id)
            .unwrap();
        (item["status"].clone(), item["revision"].clone())
    };
    assert_eq!(status_of(&holder), (json!("revoked"), json!("2")));
    assert_eq!(status_of(&other_holder), (json!("expired"), json!("1")));
    // Neither a token, a stored digest nor any further field is projected.
    let digests: Vec<String> =
        sqlx::query_scalar("SELECT encode(secret_hash, 'hex') FROM aw.api_tokens")
            .fetch_all(&admin)
            .await
            .unwrap();
    let both = format!("{member_list}{owner_list}");
    for secret in digests.iter().map(String::as_str).chain(
        [&member_agent_issued, &managing[0], &managing[1], &holder]
            .map(|issued| issued["token"].as_str().unwrap()),
    ) {
        assert!(!both.contains(secret));
    }
    for item in member_items.iter().chain(owner_items) {
        let mut keys: Vec<&String> = item.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "authority",
                "credential_id",
                "expires_at",
                "principal_id",
                "revision",
                "status"
            ]
        );
    }
    let first = json_ok(
        list(format!("{credentials_url}?limit=1"), &member_cookie).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(first["items"], json!([member_items[0]]));
    let next = first["next_cursor"].as_str().unwrap();
    let next_url = format!("{credentials_url}?limit=1&page_cursor={next}");
    let last = json_ok(list(next_url.clone(), &member_cookie).await, StatusCode::OK).await;
    assert_eq!(last, json!({"items":[member_items[1]],"next_cursor":null}));
    json_error(
        list(next_url.clone(), &cookie).await,
        StatusCode::BAD_REQUEST,
        "cursor_invalid",
    )
    .await;
    // No bearer is admitted, whatever its ceiling.
    for token in [&managing[0], &managing[1], &member_agent_issued]
        .map(|issued| issued["token"].as_str().unwrap())
        .into_iter()
        .chain([bearer_a.as_str()])
    {
        let denied = hub.get(&credentials_url).bearer_auth(token);
        json_error(
            denied.send().await.unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
    }
    let other_url = format!("/v1/workspaces/{workspace_b}/credentials");
    for request in [
        hub.get(&other_url)
            .bearer_auth(managing[0]["token"].as_str().unwrap()),
        hub.get(&other_url).header("Cookie", &member_cookie),
    ] {
        json_error(
            request.send().await.unwrap(),
            StatusCode::NOT_FOUND,
            "not_found",
        )
        .await;
    }
    json_error(
        hub.get(&credentials_url).send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    // A viewer has no credentials.manage.
    let set_role = |role: &'static str| {
        sqlx::query("UPDATE aw.memberships SET role = $2 WHERE principal_id = $1::uuid")
            .bind(member_principal.as_str())
            .bind(role)
            .execute(&admin)
    };
    set_role("viewer").await.unwrap();
    json_error(
        list(credentials_url.clone(), &member_cookie).await,
        StatusCode::FORBIDDEN,
        "permission_denied",
    )
    .await;
    set_role("member").await.unwrap();
    // Revocation is reported identically by both routes and retires the cursor.
    let target = member_agent_issued["credential"]["credential_id"]
        .as_str()
        .unwrap();
    let revoked = hub
        .post(&format!("{credentials_url}/{target}/revoke"))
        .header("Origin", ORIGIN)
        .header("Cookie", &member_cookie)
        .header("X-AW-CSRF", &member_csrf)
        .json(&json!({ "expected_revision": "1", "reason": "listing" }))
        .send()
        .await
        .unwrap();
    let revoked = json_ok(revoked, StatusCode::OK).await;
    assert_eq!(revoked["revision"], "2");
    let after = json_ok(
        list(credentials_url.clone(), &member_cookie).await,
        StatusCode::OK,
    )
    .await;
    assert!(after["items"].as_array().unwrap().contains(&revoked));
    json_error(
        list(next_url, &member_cookie).await,
        StatusCode::CONFLICT,
        "scope_changed",
    )
    .await;
    let rotating_id = rotating["credential"]["credential_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let rotated = hub
        .post(&format!(
            "/v1/workspaces/{workspace_a}/credentials/{rotating_id}/rotate"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "expected_revision": "1", "reason": "rotate" }))
        .send()
        .await
        .unwrap();
    let rotated = json_ok(rotated, StatusCode::OK).await;
    let replacement = rotated["token"].as_str().unwrap().to_owned();
    assert_ne!(
        rotated["credential"]["credential_id"].as_str().unwrap(),
        rotating_id
    );
    let predecessor = hub
        .get(&format!("/v1/workspaces/{workspace_a}"))
        .header("Authorization", format!("Bearer {rotating_token}"))
        .send()
        .await
        .unwrap();
    json_error(predecessor, StatusCode::UNAUTHORIZED, "invalid_credential").await;
    let successor = hub
        .get(&format!("/v1/workspaces/{workspace_a}"))
        .header("Authorization", format!("Bearer {replacement}"))
        .send()
        .await
        .unwrap();
    json_ok(successor, StatusCode::OK).await;
    let again = hub
        .post(&format!(
            "/v1/workspaces/{workspace_a}/credentials/{rotating_id}/rotate"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "expected_revision": "1", "reason": "rotate revoked" }))
        .send()
        .await
        .unwrap();
    json_error(again, StatusCode::CONFLICT, "invalid_transition").await;
    let still = hub
        .get(&format!("/v1/workspaces/{workspace_a}"))
        .header("Authorization", format!("Bearer {replacement}"))
        .send()
        .await
        .unwrap();
    json_ok(still, StatusCode::OK).await;
    let runtime = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect(runtime_url.as_str())
        .await
        .unwrap();
    let workspace_uuid = uuid::Uuid::parse_str(&workspace_a).unwrap();
    let rotating_uuid = uuid::Uuid::parse_str(&rotating_id).unwrap();
    let active_successors: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.api_tokens
         WHERE workspace_id = $1 AND previous_token_id = $2 AND revoked_at IS NULL",
    )
    .bind(workspace_uuid)
    .bind(rotating_uuid)
    .fetch_one(&runtime)
    .await
    .unwrap();
    assert_eq!(active_successors, 1);
    let predecessor_active: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL FROM aw.api_tokens
         WHERE workspace_id = $1 AND api_token_id = $2",
    )
    .bind(workspace_uuid)
    .bind(rotating_uuid)
    .fetch_one(&runtime)
    .await
    .unwrap();
    assert!(!predecessor_active);
    runtime.close().await;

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

    // Ownership of the target, not only `credentials.manage`, bounds revoke and
    // rotate. A foreign credential is indistinguishable from an unknown one.
    let mint = |cookie: &str, csrf: &str, principal: &str| {
        let request = hub
            .post(&format!("/v1/workspaces/{workspace_a}/credentials"))
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({
                "principal_id": principal,
                "authority": { "scopes": ["workspace.read"] },
                "expires_at": expires
            }))
            .send();
        async move { json_ok(request.await.unwrap(), StatusCode::CREATED).await }
    };
    let manage = |cookie: &str, csrf: &str, id: &str, action: &str| {
        hub.post(&format!(
            "/v1/workspaces/{workspace_a}/credentials/{id}/{action}"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", cookie)
        .header("X-AW-CSRF", csrf)
        .json(&json!({ "expected_revision": "1", "reason": "ownership" }))
        .send()
    };
    let id_of = |issued: &Value| {
        issued["credential"]["credential_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let works = |issued: &Value| {
        hub.get(&format!("/v1/workspaces/{workspace_a}"))
            .header(
                "Authorization",
                format!("Bearer {}", issued["token"].as_str().unwrap()),
            )
            .send()
    };
    let target = mint(&cookie, &csrf, &owner_principal).await;
    let unknown = Uuid::new_v4().to_string();
    for action in ["revoke", "rotate"] {
        for id in [&id_of(&target), &unknown] {
            json_error(
                manage(&member_cookie, &member_csrf, id, action)
                    .await
                    .unwrap(),
                StatusCode::NOT_FOUND,
                "not_found",
            )
            .await;
        }
    }
    json_ok(works(&target).await.unwrap(), StatusCode::OK).await;
    // Repeating an already applied revoke discloses nothing to a non-owner.
    json_ok(
        manage(&cookie, &csrf, &id_of(&target), "revoke")
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    json_error(
        manage(&member_cookie, &member_csrf, &id_of(&target), "revoke")
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;

    // The principal itself, then the workspace owner for containment.
    let own = mint(&member_cookie, &member_csrf, &member_principal).await;
    for _ in 0..2 {
        json_ok(
            manage(&member_cookie, &member_csrf, &id_of(&own), "revoke")
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
    }
    let contained = mint(&member_cookie, &member_csrf, &member_principal).await;
    json_ok(
        manage(&cookie, &csrf, &id_of(&contained), "revoke")
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    json_error(
        works(&contained).await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "invalid_credential",
    )
    .await;

    // The direct owner of an agent. An admin is no owner of it.
    let owned = json_ok(
        hub.post(&format!("/v1/workspaces/{workspace_a}/agents"))
            .header("Origin", ORIGIN)
            .header("Cookie", &member_cookie)
            .header("X-AW-CSRF", &member_csrf)
            .json(&json!({"display_name":"Member agent"}))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let owned_id = owned["agent_id"].as_str().unwrap();
    let owned_token = mint(&member_cookie, &member_csrf, owned_id).await;
    json_ok(
        manage(&member_cookie, &member_csrf, &id_of(&owned_token), "revoke")
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let foreign = mint(&cookie, &csrf, &owner_principal).await;
    sqlx::query("UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid")
        .bind(&member_principal)
        .execute(&admin)
        .await
        .unwrap();
    json_error(
        manage(&member_cookie, &member_csrf, &id_of(&foreign), "revoke")
            .await
            .unwrap(),
        StatusCode::NOT_FOUND,
        "not_found",
    )
    .await;
    json_ok(works(&foreign).await.unwrap(), StatusCode::OK).await;

    // Invitations. Issuing one is declared for a web session only; the contract
    // still lets a `members.manage` token list them.
    let invitations_url = format!("/v1/workspaces/{workspace_a}/invitations");
    let manager = issue(&owner_principal, &cookie, &csrf, "members.manage").await;
    let manager = manager["token"].as_str().unwrap();
    let invitation_count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM aw.invitations").fetch_one(&admin);
    let before = invitation_count().await.unwrap();
    for role in ["owner", "viewer"] {
        json_error(
            hub.post(&invitations_url)
                .bearer_auth(manager)
                .json(&json!({ "email": "token@example.test", "role": role }))
                .send()
                .await
                .unwrap(),
            StatusCode::FORBIDDEN,
            "permission_denied",
        )
        .await;
    }
    assert_eq!(invitation_count().await.unwrap(), before);
    json_ok(
        hub.get(&invitations_url)
            .bearer_auth(manager)
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;

    let invite = |cookie: &str, csrf: &str, name: &str, role: &str| {
        let request = hub
            .post(&invitations_url)
            .header("Origin", ORIGIN)
            .header("Cookie", cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({ "email": format!("{name}@example.test"), "role": role }))
            .send();
        async move { json_ok(request.await.unwrap(), StatusCode::CREATED).await }
    };
    let accept = |issued: &Value, name: &str| {
        hub.post("/v1/auth/invitations/accept")
            .header("Origin", ORIGIN)
            .json(&json!({
                "invite_secret": issued["invite_secret"],
                "email": format!("{name}@example.test"),
                "password": member_password,
                "display_name": name
            }))
            .send()
    };
    let admit = |name: &'static str, role: &'static str| {
        let issued = invite(&cookie, &csrf, name, role);
        async move {
            let accepted = accept(&issued.await, name).await.unwrap();
            let session = cookie_from(&accepted);
            let body = json_ok(accepted, StatusCode::OK).await;
            assert_eq!(body["workspace"]["role"], role);
            let field = |key: &str| body["identity"][key].as_str().unwrap().to_owned();
            (session, field("csrf_token"), field("principal_id"))
        }
    };
    // Every refusal must read like that of a revoked invitation and leave no trace.
    let withdrawn = invite(&cookie, &csrf, "withdrawn", "viewer").await;
    let withdrawn_id = withdrawn["invitation"]["invitation_id"].as_str().unwrap();
    json_ok(
        hub.post(&format!("{invitations_url}/{withdrawn_id}/revoke"))
            .header("Origin", ORIGIN)
            .header("Cookie", &cookie)
            .header("X-AW-CSRF", &csrf)
            .json(&json!({ "expected_revision": "1", "reason": "withdrawn" }))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let generic = json_error(
        accept(&withdrawn, "withdrawn").await.unwrap(),
        StatusCode::UNAUTHORIZED,
        "invalid_credential",
    )
    .await;
    let refused = |response: Response, name: &'static str| {
        let (generic, admin) = (&generic, &admin);
        async move {
            let body = json_error(response, StatusCode::UNAUTHORIZED, "invalid_credential").await;
            assert_eq!(body["error"]["message"], generic["error"]["message"]);
            assert_eq!(
                body["error"].as_object().unwrap().len(),
                generic["error"].as_object().unwrap().len()
            );
            let created: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM aw.human_users WHERE login_key = $1)",
            )
            .bind(format!("{name}@example.test"))
            .fetch_one(admin)
            .await
            .unwrap();
            assert!(!created, "{name}");
        }
    };

    // A removed owner cannot return through an invitation issued before removal.
    let (removed_cookie, removed_csrf, removed_id) = admit("removed", "owner").await;
    let comeback = invite(&removed_cookie, &removed_csrf, "comeback", "owner").await;
    json_ok(
        hub.post(&format!(
            "/v1/workspaces/{workspace_a}/members/{removed_id}/revoke"
        ))
        .header("Origin", ORIGIN)
        .header("Cookie", &cookie)
        .header("X-AW-CSRF", &csrf)
        .json(&json!({ "expected_revision": "1", "reason": "removed" }))
        .send()
        .await
        .unwrap(),
        StatusCode::OK,
    )
    .await;
    refused(accept(&comeback, "comeback").await.unwrap(), "comeback").await;

    // The issuer must still be able to issue the same invitation: an admin holds no
    // `members.manage`, a member assigns nothing, a disabled account cannot act.
    let (issuer_cookie, issuer_csrf, issuer_id) = admit("issuer", "owner").await;
    let for_owner = invite(&issuer_cookie, &issuer_csrf, "lateowner", "owner").await;
    let for_viewer = invite(&issuer_cookie, &issuer_csrf, "lateviewer", "viewer").await;
    let alter = |sql: &'static str| sqlx::query(sql).bind(issuer_id.as_str()).execute(&admin);
    const RESTORE_ROLE: &str =
        "UPDATE aw.memberships SET role = 'owner' WHERE principal_id = $1::uuid";
    for (lose, restore) in [
        (
            "UPDATE aw.memberships SET role = 'admin' WHERE principal_id = $1::uuid",
            RESTORE_ROLE,
        ),
        (
            "UPDATE aw.memberships SET role = 'member' WHERE principal_id = $1::uuid",
            RESTORE_ROLE,
        ),
        (
            "UPDATE aw.human_users SET disabled_at = clock_timestamp() WHERE user_id =
                (SELECT user_id FROM aw.memberships WHERE principal_id = $1::uuid)",
            "UPDATE aw.human_users SET disabled_at = NULL WHERE user_id =
                (SELECT user_id FROM aw.memberships WHERE principal_id = $1::uuid)",
        ),
    ] {
        alter(lose).await.unwrap();
        refused(accept(&for_owner, "lateowner").await.unwrap(), "lateowner").await;
        refused(
            accept(&for_viewer, "lateviewer").await.unwrap(),
            "lateviewer",
        )
        .await;
        alter(restore).await.unwrap();
    }
    json_ok(
        accept(&for_viewer, "lateviewer").await.unwrap(),
        StatusCode::OK,
    )
    .await;

    // An acceptance racing a management command waits on the workspace clock before
    // it locks the invitation, then decides on what that command committed.
    let mut managing_tx = admin.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM aw.workspace_clocks WHERE workspace_id = $1::uuid FOR UPDATE")
        .bind(workspace_a.as_str())
        .execute(&mut *managing_tx)
        .await
        .unwrap();
    let racing = tokio::spawn(accept(&for_owner, "lateowner"));
    timeout(Duration::from_secs(20), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                WHERE usename = $1 AND wait_event_type = 'Lock')",
        )
        .bind(&runtime_role)
        .fetch_one(&admin)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("acceptance waits for the workspace clock");
    sqlx::query("SELECT 1 FROM aw.invitations WHERE invitation_id = $1::uuid FOR UPDATE NOWAIT")
        .bind(for_owner["invitation"]["invitation_id"].as_str().unwrap())
        .execute(&mut *managing_tx)
        .await
        .expect("a waiting acceptance holds no invitation lock");
    sqlx::query(
        "UPDATE aw.memberships SET removed_at = clock_timestamp(), revision = revision + 1
         WHERE principal_id = $1::uuid",
    )
    .bind(issuer_id.as_str())
    .execute(&mut *managing_tx)
    .await
    .unwrap();
    managing_tx.commit().await.unwrap();
    refused(racing.await.unwrap().unwrap(), "lateowner").await;

    let person = |(cookie, csrf, principal)| Person {
        cookie,
        csrf,
        principal,
    };
    let check = GrantCheck {
        hub: &hub,
        admin: &admin,
        runtime_role: &runtime_role,
        workspace: &workspace_a,
        owner: person((cookie.clone(), csrf.clone(), owner_principal.clone())),
        steward: person(admit("steward", "admin").await),
        peer: person(admit("peer", "admin").await),
        reader: person(admit("reader", "member").await),
        expires: &expires,
    };
    check.run().await;
    check.groups().await;
    check.group_lifecycle().await;
    check.lineage().await;
    check.rechecks().await;
    check.inbox_marks().await;
    check.inbox_ack().await;
    check.subscriptions().await;
    check.workspace_receipts(&owner_password).await;
    check.service_principals(&workspace_b).await;
    check.project_repositories(&workspace_b).await;
    check.member_grants(&workspace_b).await;
    check.session_lifecycle().await;
    check.agent_registry_mutations().await;
    check.owners().await;

    let _ = member_id;
    let _ = proof_from_cookie(&cookie);
}
