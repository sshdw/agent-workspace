use std::{process::Stdio, sync::Once, time::Duration};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use cookie::{Cookie, SameSite};
use rmcp::{
    ClientLifecycleMode, ClientServiceExt, ServiceExt,
    model::{ClientConfig, ProtocolVersion},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use sha2::{Digest, Sha256};
use sqlx::{
    migrate::Migrator,
    postgres::{PgListener, PgPoolOptions},
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);

fn http_client() -> reqwest::Client {
    static TLS: Once = Once::new();
    TLS.call_once(|| {
        assert!(
            rustls::crypto::ring::default_provider()
                .install_default()
                .is_ok()
        );
    });
    reqwest::Client::builder().timeout(LIMIT).build().unwrap()
}

#[tokio::test]
async fn http_json_sse_and_both_mcp_lifecycles() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_aw-stack-spike"))
        .arg("serve")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let origin = timeout(LIMIT, stdout.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let client = http_client();

    let ready: serde_json::Value = client
        .get(format!("{origin}/probe"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ready, serde_json::json!({"ready": true}));

    let events = format!("{origin}/events");
    let response = client
        .get(&events)
        .header("last-event-id", "41")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let response = response.text().await.unwrap();
    assert!(response.contains("id: 42\n"));
    assert!(response.contains("event: probe\n"));
    assert_eq!(
        client
            .get(&events)
            .header("last-event-id", "invalid")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    let mcp_uri = format!("{origin}/mcp");
    for (version, lifecycle) in [
        (
            ProtocolVersion::V_2025_11_25,
            ClientLifecycleMode::Initialize,
        ),
        (
            ProtocolVersion::V_2026_07_28,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        ),
    ] {
        let transport = StreamableHttpClientTransport::with_client(
            client.clone(),
            StreamableHttpClientTransportConfig::with_uri(mcp_uri.clone()),
        );
        let mcp = timeout(
            LIMIT,
            ClientConfig::default()
                .with_protocol_version(version.clone())
                .serve_with_lifecycle(transport, lifecycle),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(mcp.peer_info().unwrap().protocol_version, version);
        let tools = timeout(LIMIT, mcp.list_tools(None)).await.unwrap().unwrap();
        assert_eq!(tools.tools[0].name, "probe");
        timeout(LIMIT, mcp.cancel()).await.unwrap().unwrap();
    }
    child.kill().await.unwrap();
}

#[tokio::test]
async fn stdio_mcp_legacy_initialize_and_discovery() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aw-stack-spike"));
    command.arg("stdio");
    let version = ProtocolVersion::V_2025_11_25;
    let mcp = timeout(
        LIMIT,
        ClientConfig::default()
            .with_protocol_version(version.clone())
            .serve(TokioChildProcess::new(command).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(mcp.peer_info().unwrap().protocol_version, version);
    let tools = timeout(LIMIT, mcp.list_tools(None)).await.unwrap().unwrap();
    assert_eq!(tools.tools[0].name, "probe");
    timeout(LIMIT, mcp.cancel()).await.unwrap().unwrap();
}

#[test]
fn password_cookie_and_token_primitives() {
    let argon2 = Argon2::default();
    let password = b"compatibility fixture";
    let encoded = argon2.hash_password(password).unwrap().to_string();
    let second = argon2.hash_password(password).unwrap().to_string();
    assert!(encoded.starts_with("$argon2id$"));
    assert_ne!(encoded, second);
    let parsed = PasswordHash::new(&encoded).unwrap();
    assert!(argon2.verify_password(password, &parsed).is_ok());
    assert!(
        argon2
            .verify_password(b"different fixture", &parsed)
            .is_err()
    );

    let mut token = [0u8; 32];
    getrandom::fill(&mut token).unwrap();
    let fingerprint = Sha256::digest(token);
    assert!(bool::from(
        fingerprint
            .as_slice()
            .ct_eq(Sha256::digest(token).as_slice())
    ));
    assert!(!bool::from(
        fingerprint
            .as_slice()
            .ct_eq(Sha256::digest([0; 32]).as_slice())
    ));

    let rendered = Cookie::build(("probe_session", "fixture"))
        .http_only(true)
        .secure(true)
        .same_site(SameSite::Lax)
        .path("/")
        .build()
        .to_string();
    let parsed = Cookie::parse(rendered).unwrap();
    assert_eq!(parsed.http_only(), Some(true));
    assert_eq!(parsed.secure(), Some(true));
    assert_eq!(parsed.same_site(), Some(SameSite::Lax));
}

#[tokio::test]
#[ignore = "requires an isolated live PostgreSQL 18 server"]
async fn postgres_migration_transaction_and_notification() {
    let url = std::env::var("AW_STACK_SPIKE_DATABASE_URL").unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(LIMIT)
        .connect(&url)
        .await
        .expect("connect to disposable PostgreSQL");
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(database, "aw_stack_spike", "use a disposable database");
    let version: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&pool)
        .await
        .unwrap();
    println!("PostgreSQL server_version_num={version}");
    assert_eq!(version, "180007");

    let migrator = Migrator::new(std::path::Path::new("migrations"))
        .await
        .unwrap();
    migrator.run(&pool).await.unwrap();
    migrator.run(&pool).await.unwrap();

    let mut listener = PgListener::connect_with(&pool).await.unwrap();
    listener.listen("stack_spike").await.unwrap();
    let id = getrandom::u64().unwrap().to_string();
    let rolled_back = format!("rollback-{id}");
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO stack_spike_probe (id) VALUES ($1)")
        .bind(&rolled_back)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT pg_notify('stack_spike', $1)")
        .bind(&rolled_back)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM stack_spike_probe WHERE id = $1)")
            .bind(&rolled_back)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!found);

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO stack_spike_probe (id) VALUES ($1)")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT pg_notify('stack_spike', $1)")
        .bind(&id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let notification = timeout(LIMIT, listener.recv()).await.unwrap().unwrap();
    assert_eq!(notification.payload(), id);
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM stack_spike_probe WHERE id = $1)")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(found);
}
