use std::{borrow::Cow, convert::Infallible, error::Error, sync::Arc};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::sse::{Event, Sse},
    routing::get,
};
use clap::{Parser, Subcommand};
use futures_util::{Stream, stream};
use rmcp::{
    RoleServer, ServerHandler, ServiceExt,
    model::{
        ErrorData, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
        ServerConfig, Tool,
    },
    service::RequestContext,
    transport::{
        stdio,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
        },
    },
};
use serde::Serialize;
use tokio::net::TcpListener;
use utoipa::{OpenApi, ToSchema};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Schema,
    Serve,
    Stdio,
    Tls,
}

#[derive(Serialize, ToSchema)]
struct Probe {
    ready: bool,
}

#[utoipa::path(get, path = "/probe", responses((status = 200, body = Probe)))]
async fn probe() -> Json<Probe> {
    Json(Probe { ready: true })
}

async fn events(
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    let cursor = match headers.get("last-event-id") {
        None => 0,
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?,
    };
    let next = cursor.checked_add(1).ok_or(StatusCode::BAD_REQUEST)?;
    let frame = Event::default()
        .id(next.to_string())
        .event("probe")
        .data("ready");
    Ok(Sse::new(stream::iter([Ok(frame)])))
}

#[derive(OpenApi)]
#[openapi(paths(probe), components(schemas(Probe)))]
struct ProbeApi;

#[derive(Clone)]
struct McpProbe;

impl ServerHandler for McpProbe {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25])
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let input_schema = serde_json::Map::from_iter([("type".into(), "object".into())]);
        Ok(ListToolsResult::with_all_items(vec![Tool::new(
            "probe",
            "A fixture for transport discovery",
            Arc::new(input_schema),
        )]))
    }
}

fn router() -> Router {
    let mcp = StreamableHttpService::new(
        || Ok(McpProbe),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    Router::new()
        .route("/probe", get(probe))
        .route("/events", get(events))
        .nest_service("/mcp", mcp)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    match Cli::parse().command {
        Command::Schema => println!("{}", ProbeApi::openapi().to_json()?),
        Command::Serve => {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            println!("http://{}", listener.local_addr()?);
            axum::serve(listener, router()).await?;
        }
        Command::Stdio => {
            McpProbe.serve(stdio()).await?.waiting().await?;
        }
        Command::Tls => {
            rustls::crypto::ring::default_provider()
                .install_default()
                .map_err(|_| "TLS provider was already initialized")?;
            let response = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()?
                .get("https://www.rust-lang.org/")
                .send()
                .await?
                .error_for_status()?;
            println!("HTTPS {}", response.status());
        }
    }
    Ok(())
}
