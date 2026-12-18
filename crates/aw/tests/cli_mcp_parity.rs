//! A refusal is not a successful or active MCP transport.
use std::{net::TcpListener, process::Command};

use serde_json::Value;
use uuid::Uuid;

#[test]
fn stdio_unavailable_is_not_a_protocol_response() {
    let output = Command::new(env!("CARGO_BIN_EXE_aw"))
        .arg("mcp")
        .env_remove("AW_HUB_BEARER")
        .output()
        .expect("launch CLI");
    assert_eq!(output.status.code(), Some(6));
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "capability_unavailable");
}

#[test]
fn disconnected_read_is_not_a_permission_decision() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let peer = std::thread::spawn(move || {
        // The peer closes before returning any status or body.
        drop(listener.accept().unwrap());
    });
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let output = Command::new(env!("CARGO_BIN_EXE_aw"))
        .args([
            "negotiate",
            "--workspace",
            &Uuid::new_v4().to_string(),
            "--base",
            &base,
            "--json",
        ])
        .env("AW_HUB_BEARER", &token)
        .output()
        .expect("launch CLI");
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&token));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["code"], "transport_failed");
    peer.join().unwrap();
}
