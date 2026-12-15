//! Runnerless Hub client for the task baseline smoke.

mod client;
mod git;
mod mcp;
mod quota_report;

use std::process::ExitCode;

use serde_json::json;
use uuid::Uuid;

use crate::client::{Call, HubClient, exit_code};

fn main() -> ExitCode {
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(6)),
        Err(error) => {
            eprintln!(
                "{}",
                json!({ "kind": "local", "code": error.code, "message": error.message })
            );
            ExitCode::from(error.exit)
        }
    }
}

struct LocalError {
    exit: u8,
    code: &'static str,
    message: &'static str,
}

fn local(exit: u8, code: &'static str, message: &'static str) -> LocalError {
    LocalError {
        exit,
        code,
        message,
    }
}

#[derive(Debug)]
struct Invocation {
    base: String,
    command: Command,
}

#[derive(Debug)]
enum Command {
    Negotiate {
        workspace: String,
    },
    Context {
        workspace: String,
        task: String,
    },
    Get {
        workspace: String,
        task: String,
    },
    Claim {
        workspace: String,
        task: String,
        revision: String,
        session: String,
        key: String,
    },
    Start {
        workspace: String,
        task: String,
        revision: String,
        attempt: String,
        lease: String,
        generation: String,
        context_version: String,
        key: String,
    },
    Result {
        workspace: String,
        task: String,
        revision: String,
        attempt: String,
        lease: String,
        generation: String,
        context_version: String,
        summary: String,
        key: String,
    },
    ResultGet {
        workspace: String,
        task: String,
        result: String,
    },
    Operation {
        workspace: String,
        operation: String,
    },
    QuotaList {
        workspace: String,
    },
    QuotaDashboard {
        workspace: String,
        pool: String,
    },
    QuotaReport {
        workspace: String,
        pool: String,
        key: String,
        payload: String,
    },
}

fn run(args: &[String]) -> Result<i32, LocalError> {
    if args.first().is_some_and(|arg| arg == "mcp") {
        return Err(local(6, "capability_unavailable", mcp::blocked_reason()));
    }
    if !args.iter().any(|arg| arg == "--json") {
        return Err(local(2, "json_required", "pass --json for machine output"));
    }
    let invocation = parse(args)?;
    let bearer = std::env::var("AW_HUB_BEARER").map_err(|_| {
        local(
            3,
            "credential_missing",
            "set AW_HUB_BEARER to the scoped token",
        )
    })?;
    let client = HubClient::new(invocation.base, &bearer).map_err(|_| {
        local(
            3,
            "credential_rejected",
            "the bearer credential was rejected locally",
        )
    })?;
    let call = command_call(&invocation.command)?;
    let runtime = tokio_runtime()?;
    let response = runtime
        .block_on(client.call(call))
        .map_err(|_| local(5, "transport_failed", "the Hub request failed"))?;
    if (200..300).contains(&response.status) {
        println!("{}", response.body);
        Ok(0)
    } else {
        eprint!("{}", response.body);
        if !response.body.ends_with('\n') {
            eprintln!();
        }
        Ok(exit_code(response.status))
    }
}

fn tokio_runtime() -> Result<tokio::runtime::Runtime, LocalError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| local(6, "runtime_failed", "the client runtime could not start"))
}

fn command_call(command: &Command) -> Result<Call, LocalError> {
    Ok(match command {
        Command::Negotiate { workspace } => Call {
            method: "POST",
            path: format!("/v1/workspaces/{workspace}/negotiate"),
            body: Some(json!({
                "client_kind": "cli",
                "client_version": "0.1.0",
                "versions": ["1.0"],
                "capabilities": ["workspace.read", "tasks.read", "tasks.claim", "tasks.update", "tasks.result", "operations.read"],
            })),
            idempotency_key: None,
        },
        Command::Context { workspace, task } => Call {
            method: "GET",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}/context"),
            body: None,
            idempotency_key: None,
        },
        Command::Get { workspace, task } => Call {
            method: "GET",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}"),
            body: None,
            idempotency_key: None,
        },
        Command::Claim {
            workspace,
            task,
            revision,
            session,
            key,
        } => Call {
            method: "POST",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}/claim"),
            body: Some(json!({
                "expected_revision": revision,
                "session_id": session,
            })),
            idempotency_key: Some(key.clone()),
        },
        Command::Start {
            workspace,
            task,
            revision,
            attempt,
            lease,
            generation,
            context_version,
            key,
        } => Call {
            method: "POST",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}/start"),
            body: Some(json!({
                "expected_revision": revision,
                "context_version": context_version,
                "ownership": {
                    "attempt_id": attempt,
                    "lease_id": lease,
                    "generation": generation,
                },
            })),
            idempotency_key: Some(key.clone()),
        },
        Command::Result {
            workspace,
            task,
            revision,
            attempt,
            lease,
            generation,
            context_version,
            summary,
            key,
        } => Call {
            method: "POST",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}/results"),
            body: Some(json!({
                "expected_revision": revision,
                "summary": summary,
                "context_version": context_version,
                "ownership": {
                    "attempt_id": attempt,
                    "lease_id": lease,
                    "generation": generation,
                },
            })),
            idempotency_key: Some(key.clone()),
        },
        Command::ResultGet {
            workspace,
            task,
            result,
        } => Call {
            method: "GET",
            path: format!("/v1/workspaces/{workspace}/tasks/{task}/results/{result}"),
            body: None,
            idempotency_key: None,
        },
        Command::Operation {
            workspace,
            operation,
        } => Call {
            method: "GET",
            path: format!("/v1/workspaces/{workspace}/operations/{operation}"),
            body: None,
            idempotency_key: None,
        },
        Command::QuotaList { workspace } => {
            let request = quota_report::list_pools(workspace);
            Call {
                method: request.method,
                path: request.path,
                body: request.body,
                idempotency_key: request.idempotency_key,
            }
        }
        Command::QuotaDashboard { workspace, pool } => {
            let request = quota_report::dashboard(workspace, pool);
            Call {
                method: request.method,
                path: request.path,
                body: request.body,
                idempotency_key: request.idempotency_key,
            }
        }
        Command::QuotaReport {
            workspace,
            pool,
            key,
            payload,
        } => {
            let request = quota_report::report(workspace, pool, key, payload).map_err(|_| {
                local(
                    2,
                    "payload_invalid",
                    "the quota payload must be a JSON object",
                )
            })?;
            Call {
                method: request.method,
                path: request.path,
                body: request.body,
                idempotency_key: request.idempotency_key,
            }
        }
    })
}

fn parse(args: &[String]) -> Result<Invocation, LocalError> {
    let mut base = None;
    let mut words = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => index += 1,
            "--base" => {
                base = Some(
                    args.get(index + 1)
                        .ok_or(local(2, "base_missing", "pass --base with the Hub origin"))?
                        .clone(),
                );
                index += 2;
            }
            _ => {
                words.push(args[index].clone());
                index += 1;
            }
        }
    }
    let base = base.ok_or(local(2, "base_missing", "pass --base with the Hub origin"))?;
    if !(base.starts_with("https://") || base.starts_with("http://127.0.0.1")) {
        return Err(local(
            2,
            "base_rejected",
            "the Hub origin must be https or a loopback http origin",
        ));
    }
    let command = parse_command(&words)?;
    Ok(Invocation { base, command })
}

fn flag<'a>(args: &'a [String], name: &str) -> Result<&'a str, LocalError> {
    args.windows(2)
        .find(|pair| pair[0] == format!("--{name}"))
        .map(|pair| pair[1].as_str())
        .ok_or(local(2, "argument_missing", "a required flag is missing"))
}

fn uuid_flag(args: &[String], name: &str) -> Result<String, LocalError> {
    let value = flag(args, name)?;
    let id = Uuid::parse_str(value).map_err(|_| local(2, "id_invalid", "a flag is not a UUID"))?;
    if value != id.to_string() {
        return Err(local(2, "id_invalid", "a flag is not a lowercase UUID"));
    }
    Ok(id.to_string())
}

fn parse_command(words: &[String]) -> Result<Command, LocalError> {
    let (head, rest) = words
        .split_first()
        .ok_or(local(2, "command_missing", "pass a command"))?;
    match (head.as_str(), rest.first().map(String::as_str)) {
        ("negotiate", None) => Ok(Command::Negotiate {
            workspace: uuid_flag(rest, "workspace")?,
        }),
        ("negotiate", Some("--workspace")) => Ok(Command::Negotiate {
            workspace: uuid_flag(rest, "workspace")?,
        }),
        ("tasks", Some("context")) => Ok(Command::Context {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
        }),
        ("tasks", Some("get")) => Ok(Command::Get {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
        }),
        ("tasks", Some("claim")) => Ok(Command::Claim {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
            revision: flag(rest, "revision")?.to_owned(),
            session: uuid_flag(rest, "session")?,
            key: uuid_flag(rest, "idempotency-key")?,
        }),
        ("tasks", Some("start")) => Ok(Command::Start {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
            revision: flag(rest, "revision")?.to_owned(),
            attempt: uuid_flag(rest, "attempt")?,
            lease: uuid_flag(rest, "lease")?,
            generation: flag(rest, "generation")?.to_owned(),
            context_version: flag(rest, "context-version")?.to_owned(),
            key: uuid_flag(rest, "idempotency-key")?,
        }),
        ("tasks", Some("result")) => Ok(Command::Result {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
            revision: flag(rest, "revision")?.to_owned(),
            attempt: uuid_flag(rest, "attempt")?,
            lease: uuid_flag(rest, "lease")?,
            generation: flag(rest, "generation")?.to_owned(),
            context_version: flag(rest, "context-version")?.to_owned(),
            summary: flag(rest, "summary")?.to_owned(),
            key: uuid_flag(rest, "idempotency-key")?,
        }),
        ("tasks", Some("result-get")) => Ok(Command::ResultGet {
            workspace: uuid_flag(rest, "workspace")?,
            task: uuid_flag(rest, "task")?,
            result: uuid_flag(rest, "result")?,
        }),
        ("operations", Some("get")) => Ok(Command::Operation {
            workspace: uuid_flag(rest, "workspace")?,
            operation: uuid_flag(rest, "operation")?,
        }),
        ("quota", Some("list")) => Ok(Command::QuotaList {
            workspace: uuid_flag(rest, "workspace")?,
        }),
        ("quota", Some("dashboard")) => Ok(Command::QuotaDashboard {
            workspace: uuid_flag(rest, "workspace")?,
            pool: uuid_flag(rest, "pool")?,
        }),
        ("quota", Some("report")) => Ok(Command::QuotaReport {
            workspace: uuid_flag(rest, "workspace")?,
            pool: uuid_flag(rest, "pool")?,
            key: uuid_flag(rest, "idempotency-key")?,
            payload: flag(rest, "payload")?.to_owned(),
        }),
        _ => Err(local(
            2,
            "command_unknown",
            "the command is not in the task smoke",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_missing_base_without_reading_a_credential() {
        let error = parse(&["--json".into(), "negotiate".into()]).unwrap_err();
        assert_eq!(error.exit, 2);
    }

    #[test]
    fn stdio_requires_protected_provisioning_before_startup() {
        let error = run(&["mcp".to_owned()]).unwrap_err();
        assert_eq!(error.exit, 6);
        assert_eq!(error.code, "capability_unavailable");
        assert!(
            error
                .message
                .contains("protected Hub credential provisioning")
        );
    }
}
