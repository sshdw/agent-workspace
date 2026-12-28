mod artifact;
mod audit;
mod config;
pub mod disclosure;
mod git;
mod health;
mod identity;
mod knowledge;
mod maintenance;
#[cfg(all(feature = "mcp-http-test", debug_assertions))]
mod mcp;
mod quota;
mod reviews;
mod task;

use std::process::ExitCode;

use aw_persistence::{MigrationError, PostgresReadiness, migrate};
use axum::Router;
use config::Config;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("aw-hub: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), &'static str> {
    match Config::load()? {
        Config::Migrate { db } => {
            migrate(db).await.map_err(|error| match error {
                MigrationError::Unavailable => "the migration datastore is unavailable",
                MigrationError::Incompatible => "the migration datastore or schema is incompatible",
                MigrationError::ApplyFailed => "the migration could not be applied",
                MigrationError::TimedOut => "the migration did not complete before its deadline",
            })?;
            println!("aw-hub: foundation migration verified");
            Ok(())
        }
        Config::Serve {
            listen,
            db,
            identity,
            artifact_root,
        } => {
            let state = health::new_state(PostgresReadiness::new(db), identity, artifact_root)?;
            let app = Router::new()
                .merge(health::health_routes())
                .merge(identity::routes())
                .merge(task::routes())
                .merge(knowledge::routes())
                .merge(artifact::routes())
                .merge(quota::routes())
                .merge(git::routes())
                .merge(reviews::routes())
                .merge(audit::routes());
            #[cfg(all(feature = "mcp-http-test", debug_assertions))]
            let app = app.merge(mcp::fixture_routes(state.clone(), listen)?);
            let app = app.with_state(state.clone());
            let listener = tokio::net::TcpListener::bind(listen)
                .await
                .map_err(|_| "could not bind the Hub listener")?;
            let port = listener
                .local_addr()
                .map_err(|_| "could not inspect the Hub listener")?
                .port();
            println!("aw-hub: listening on port {port}");
            tokio::select! {
                result = axum::serve(listener, app) => result.map_err(|_| "the Hub listener stopped"),
                never = maintenance::run(state.datastore, state.tasks) => never,
            }
        }
    }
}
