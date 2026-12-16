//! Real Hub HTTP MCP protocol checks using the existing disposable task fixture.
//! This reqwest peer is independent of rmcp, not a user harness compatibility test.

use reqwest::{RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

use super::{Hub, ORIGIN, json_at};

pub(super) struct Fixture<'a> {
    pub hub: &'a Hub,
    pub admin: &'a PgPool,
    pub token: &'a str,
    pub credential_id: &'a str,
    pub session: &'a str,
    pub workspace: &'a str,
    pub other_workspace: &'a str,
    pub project: &'a str,
    pub agent: &'a str,
    pub cookie: &'a str,
    pub csrf: &'a str,
}

const PROTOCOL: &str = "2025-11-25";
const HOST: &str = "hub.example.test";
const ACCEPT: &str = "application/json, text/event-stream";

impl Fixture<'_> {
    fn raw(&self) -> RequestBuilder {
        self.hub
            .client
            .post(format!("{}/mcp", self.hub.base))
            .header(header::HOST, HOST)
            .header(header::ACCEPT, ACCEPT)
            .header("X-AW-Version", "1.0")
    }

    fn mcp(&self) -> RequestBuilder {
        self.raw()
            .bearer_auth(self.token)
            .header("MCP-Protocol-Version", PROTOCOL)
    }

    async fn rpc(&self, id: u64, method: &str, params: Value) -> (Value, String) {
        rpc(self.mcp(), id, method, params).await
    }

    async fn tool(&self, id: u64, name: &str, arguments: Value) -> Value {
        let (body, request_id) = self
            .rpc(
                id,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        assert_eq!(body["result"]["isError"], false, "{name}: {body}");
        assert!(Uuid::parse_str(&request_id).is_ok());
        let result = &body["result"]["structuredContent"];
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .expect("JSON text result");
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *result);
        result["data"].clone()
    }

    async fn context(&self, task: &str) -> Value {
        let response = self
            .hub
            .client
            .get(format!(
                "{}/v1/workspaces/{}/tasks/{task}/context",
                self.hub.base, self.workspace
            ))
            .bearer_auth(self.token)
            .header("X-AW-Version", "1.0")
            .send()
            .await
            .unwrap();
        json_at(response, StatusCode::OK).await
    }
}

async fn rpc(request: RequestBuilder, id: u64, method: &str, params: Value) -> (Value, String) {
    let response = request
        .json(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        .send()
        .await
        .expect("send MCP request to the local Hub");
    assert_eq!(
        response.headers()["content-type"],
        "application/json",
        "{method}"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-aw-version"], "1.0");
    assert!(response.headers().get("mcp-session-id").is_none());
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let body = json_at(response, StatusCode::OK).await;
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], id);
    (body, request_id)
}

async fn denied(request: RequestBuilder, status: StatusCode, code: &str) {
    let response = request.send().await.unwrap();
    let request_id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let body = json_at(response, status).await;
    assert_eq!(body["error"]["code"], code);
    assert_eq!(body["error"]["request_id"], request_id);
}

async fn blocked_by(admin: &PgPool, blocker: i32, statement: &str) -> i32 {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let pid: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE datname = current_database()
                 AND $1 = ANY(pg_blocking_pids(pid)) AND query LIKE $2",
            )
            .bind(blocker)
            .bind(statement)
            .fetch_optional(admin)
            .await
            .unwrap();
            if let Some(pid) = pid {
                return pid;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the independent transaction must be waiting at the intended SQL boundary")
}

pub(super) async fn exercise(fixture: Fixture<'_>) {
    let Fixture {
        hub,
        admin,
        workspace,
        other_workspace,
        token,
        credential_id,
        session,
        project,
        agent,
        cookie,
        csrf,
    } = fixture;
    let (initialized, _) = rpc(
        fixture.raw().bearer_auth(token),
        1,
        "initialize",
        json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "aw-product-gateway-reqwest", "version": "0.13.5"},
        }),
    )
    .await;
    assert_eq!(
        initialized["result"]["protocolVersion"], PROTOCOL,
        "{initialized}"
    );
    let notice = fixture
        .mcp()
        .json(&json!({
            "jsonrpc": "2.0", "method": "notifications/initialized",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(notice.status(), StatusCode::ACCEPTED);
    assert!(notice.headers().get("mcp-session-id").is_none());
    assert!(notice.bytes().await.unwrap().is_empty());

    for method in [reqwest::Method::GET, reqwest::Method::DELETE] {
        let response = hub
            .client
            .request(method, format!("{}/mcp", hub.base))
            .header(header::HOST, HOST)
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    let list_message = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let (list, _) = fixture.rpc(2, "tools/list", json!({})).await;
    let tools = list["result"]["tools"]
        .as_array()
        .expect("a real tool list");
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "aw.capabilities.negotiate",
            "aw.operations.get",
            "aw.tasks.claim",
            "aw.tasks.get",
            "aw.tasks.result",
            "aw.tasks.start",
        ]
    );
    for tool in tools {
        assert!(tool["inputSchema"].is_object());
        assert!(tool["outputSchema"].is_object());
        assert!(!tool.to_string().contains("\"$ref\""));
    }

    denied(
        fixture.raw().json(&list_message),
        StatusCode::UNAUTHORIZED,
        "authentication_required",
    )
    .await;
    denied(
        fixture
            .raw()
            .header(header::COOKIE, cookie)
            .json(&list_message),
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    denied(
        fixture
            .mcp()
            .header(header::COOKIE, cookie)
            .json(&list_message),
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    denied(
        fixture.mcp().bearer_auth(token).json(&list_message),
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    denied(
        fixture
            .mcp()
            .header(header::ORIGIN, "https://other.example.test")
            .json(&list_message),
        StatusCode::FORBIDDEN,
        "origin_rejected",
    )
    .await;
    denied(
        hub.client
            .post(format!("{}/mcp", hub.base))
            .header(header::HOST, "wrong.example.test")
            .bearer_auth(token)
            .json(&list_message),
        StatusCode::FORBIDDEN,
        "origin_rejected",
    )
    .await;
    denied(
        fixture.raw().bearer_auth(token).json(&list_message),
        StatusCode::BAD_REQUEST,
        "version_invalid",
    )
    .await;
    denied(
        fixture
            .raw()
            .bearer_auth(token)
            .header("MCP-Protocol-Version", "2026-07-28")
            .json(&list_message),
        StatusCode::BAD_REQUEST,
        "version_invalid",
    )
    .await;
    denied(
        hub.client
            .post(format!("{}/mcp", hub.base))
            .header(header::HOST, HOST)
            .header(header::ACCEPT, ACCEPT)
            .header("X-AW-Version", "1.1")
            .header("MCP-Protocol-Version", PROTOCOL)
            .bearer_auth(token)
            .json(&list_message),
        StatusCode::NOT_ACCEPTABLE,
        "version_unsupported",
    )
    .await;
    denied(
        hub.client
            .post(format!("{}/mcp", hub.base))
            .header(header::HOST, HOST)
            .header(header::ACCEPT, "application/json")
            .header("X-AW-Version", "1.0")
            .header("MCP-Protocol-Version", PROTOCOL)
            .bearer_auth(token)
            .json(&list_message),
        StatusCode::BAD_REQUEST,
        "invalid_request",
    )
    .await;
    denied(
        fixture
            .mcp()
            .header(header::CONTENT_TYPE, "text/plain")
            .body(list_message.to_string()),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "media_type_unsupported",
    )
    .await;
    denied(
        fixture
            .mcp()
            .header(header::CONTENT_TYPE, "application/json")
            .body(vec![b' '; 1024 * 1024 + 1]),
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
    )
    .await;

    let duplicate = fixture
        .mcp()
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"tag":1,"tag":2}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(duplicate, StatusCode::OK).await["error"]["code"],
        -32600
    );
    let malformed = fixture
        .mcp()
        .header(header::CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_at(malformed, StatusCode::OK).await["error"]["code"],
        -32700
    );
    let (unknown, _) = fixture.rpc(4, "aw/unregistered", json!({})).await;
    assert_eq!(unknown["error"]["code"], -32601);
    let longest_method = "x".repeat(200);
    let (at_limit, _) = fixture.rpc(4, &longest_method, json!({})).await;
    assert_eq!(at_limit["error"]["code"], -32601);

    for (method, params) in [
        (String::new(), json!({})),
        ("x".repeat(201), json!({})),
        ("tools/list".to_owned(), json!([])),
        ("tools/list".to_owned(), Value::Null),
    ] {
        let response = fixture
            .mcp()
            .json(&json!({
                "jsonrpc": "2.0", "id": 4, "method": method, "params": params,
            }))
            .send()
            .await
            .unwrap();
        let error = json_at(response, StatusCode::OK).await;
        assert_eq!(error["error"]["code"], -32600);
        assert!(error["id"].is_null());
    }
    for (method, params) in [
        (format!("notifications/{}", "x".repeat(201)), json!({})),
        ("notifications/unregistered".to_owned(), Value::Null),
        ("notifications/initialized".to_owned(), json!([])),
    ] {
        denied(
            fixture
                .mcp()
                .json(&json!({"jsonrpc": "2.0", "method": method, "params": params})),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await;
    }

    let negotiated = fixture.tool(5, "aw.capabilities.negotiate", json!({
        "workspace_id": workspace,
        "body": {
            "client_kind": "mcp_http", "client_version": "0.13.5", "versions": ["1.0"],
            "capabilities": ["tasks.read", "tasks.claim", "events.read", "quota.provider.window", "lifecycle.stop"],
        },
    })).await;
    assert_eq!(negotiated["selected_version"], "1.0");
    assert_eq!(
        negotiated["capabilities"]["events.read"]["status"],
        "unsupported"
    );
    assert_eq!(
        negotiated["capabilities"]["quota.provider.window"]["status"],
        "unknown"
    );
    assert_eq!(
        negotiated["capabilities"]["lifecycle.stop"]["status"],
        "unsupported"
    );

    let created = hub
        .client
        .post(format!("{}/v1/workspaces/{workspace}/tasks", hub.base))
        .header("X-AW-Version", "1.0")
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, cookie)
        .header("X-AW-CSRF", csrf)
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "project_id": project, "title": "HTTP MCP",
            "description": "Record one task result through the MCP gateway.",
            "priority": 0, "acceptance_criteria": ["a single authorized result"],
        }))
        .send()
        .await
        .unwrap();
    let task = json_at(created, StatusCode::CREATED).await;
    let task_id = task["task_id"].as_str().unwrap();
    let read = fixture
        .tool(
            6,
            "aw.tasks.get",
            json!({"workspace_id": workspace, "task_id": task_id}),
        )
        .await;
    assert_eq!(read["task_id"], task_id);

    let (hidden, request_id) = fixture.rpc(7, "tools/call", json!({
        "name": "aw.tasks.get", "arguments": {"workspace_id": other_workspace, "task_id": task_id},
    })).await;
    assert_eq!(hidden["result"]["isError"], true);
    let error = &hidden["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["request_id"], request_id);
    assert!(hidden["result"]["structuredContent"].get("data").is_none());

    let limited = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/credentials",
            hub.base
        ))
        .header("X-AW-Version", "1.0")
        .header(header::ORIGIN, ORIGIN)
        .header(header::COOKIE, cookie)
        .header("X-AW-CSRF", csrf)
        .json(&json!({
            "principal_id": agent, "authority": {"scopes": ["workspace.read", "tasks.read"]},
            "expires_at": super::credential_expiry(),
        }))
        .send()
        .await
        .unwrap();
    let limited = json_at(limited, StatusCode::CREATED).await;
    let limited_token = limited["token"].as_str().unwrap();
    let limited_request = || {
        fixture
            .raw()
            .bearer_auth(limited_token)
            .header("MCP-Protocol-Version", PROTOCOL)
    };
    let (limited_list, _) = rpc(limited_request(), 8, "tools/list", json!({})).await;
    let names: Vec<_> = limited_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["aw.capabilities.negotiate", "aw.tasks.get"]);

    let claim_key = Uuid::new_v4().to_string();
    let claim_body = json!({"expected_revision": "1", "session_id": session});
    let claim_args = json!({
        "workspace_id": workspace, "task_id": task_id, "idempotency_key": claim_key, "body": claim_body,
    });
    let (denied_claim, request_id) = rpc(
        limited_request(),
        9,
        "tools/call",
        json!({
            "name": "aw.tasks.claim", "arguments": claim_args,
        }),
    )
    .await;
    assert_eq!(denied_claim["result"]["isError"], true);
    assert_eq!(
        denied_claim["result"]["structuredContent"]["error"]["code"],
        "permission_denied"
    );
    assert_eq!(
        denied_claim["result"]["structuredContent"]["error"]["request_id"],
        request_id
    );

    let claim = fixture.tool(10, "aw.tasks.claim", claim_args.clone()).await;
    assert_eq!(claim["lease"]["owner"]["principal_id"], agent);
    assert_eq!(claim["lease"]["session_id"], session);
    let replay = hub
        .client
        .post(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/claim",
            hub.base
        ))
        .bearer_auth(token)
        .header("X-AW-Version", "1.0")
        .header("Idempotency-Key", &claim_key)
        .json(&claim_body)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.headers()["idempotent-replay"], "true");
    let replay = json_at(replay, StatusCode::OK).await;
    assert_eq!(replay["lease"]["lease_id"], claim["lease"]["lease_id"]);
    let receipt = fixture
        .tool(
            11,
            "aw.operations.get",
            json!({
                "workspace_id": workspace, "operation_id": claim_key,
            }),
        )
        .await;
    assert_eq!(receipt["status"], "committed");
    assert_eq!(receipt["target"]["id"], task_id);
    let mut changed = claim_args.clone();
    changed["body"]["expected_revision"] = json!("2");
    let (conflict, _) = fixture
        .rpc(
            12,
            "tools/call",
            json!({
                "name": "aw.tasks.claim", "arguments": changed,
            }),
        )
        .await;
    assert_eq!(
        conflict["result"]["structuredContent"]["error"]["code"],
        "idempotency_conflict"
    );

    let ownership = json!({
        "attempt_id": claim["lease"]["attempt_id"],
        "lease_id": claim["lease"]["lease_id"],
        "generation": claim["lease"]["generation"],
    });
    let context = fixture.context(task_id).await;
    let start_key = Uuid::new_v4().to_string();
    let start = fixture
        .tool(
            13,
            "aw.tasks.start",
            json!({
                "workspace_id": workspace, "task_id": task_id, "idempotency_key": start_key,
                "body": {
                    "ownership": ownership, "expected_revision": claim["task"]["revision"],
                    "context_version": context["context_version"],
                },
            }),
        )
        .await;
    assert_eq!(start["status"], "working");
    let context = fixture.context(task_id).await;
    let result_key = Uuid::new_v4().to_string();
    let result_args = json!({
        "workspace_id": workspace, "task_id": task_id, "idempotency_key": result_key,
        "body": {
            "ownership": ownership, "expected_revision": start["revision"],
            "context_version": context["context_version"], "summary": "One authorized MCP result.",
        },
    });
    let result = fixture
        .tool(14, "aw.tasks.result", result_args.clone())
        .await;
    assert_eq!(result["summary"], "One authorized MCP result.");
    let replay = fixture
        .tool(15, "aw.tasks.result", result_args.clone())
        .await;
    assert_eq!(replay, result);
    let result_id = result["result_id"].as_str().unwrap();
    let read = hub
        .client
        .get(format!(
            "{}/v1/workspaces/{workspace}/tasks/{task_id}/results/{result_id}",
            hub.base
        ))
        .bearer_auth(token)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    let read = json_at(read, StatusCode::OK).await;
    assert_eq!(read["result_id"], result_id);
    assert_eq!(read["summary"], result["summary"]);

    let workspace_id = Uuid::parse_str(workspace).unwrap();
    let task_uuid = Uuid::parse_str(task_id).unwrap();
    let result_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM aw.task_results WHERE workspace_id = $1 AND task_id = $2",
    )
    .bind(workspace_id)
    .bind(task_uuid)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(result_count, 1);
    for (action, operation_id) in [
        ("tasks.claim", claim_key),
        ("tasks.update", start_key),
        ("tasks.result", result_key),
    ] {
        let records: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM aw.audit_records WHERE workspace_id = $1 AND operation_id = $2 AND actor_principal_id = $3 AND action = $4 AND result = 'succeeded'",
        ).bind(workspace_id).bind(Uuid::parse_str(&operation_id).unwrap()).bind(Uuid::parse_str(agent).unwrap())
            .bind(action).fetch_one(admin).await.unwrap();
        assert_eq!(records, 1, "one successful audit per MCP operation");
    }

    protected_error_scopes(&fixture, &claim_args).await;

    // Pause the real SDK call inside get_task, after it has taken the shared
    // workspace clock. Queue an actual HTTP revoke for the same clock. As soon
    // as the domain read commits, revoke owns the clock before body demand.
    let mut pause = admin.begin().await.unwrap();
    sqlx::query("LOCK TABLE aw.tasks IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *pause)
        .await
        .unwrap();
    let pause_pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *pause)
        .await
        .unwrap();
    let pending = tokio::spawn(fixture.mcp().json(&json!({
        "jsonrpc": "2.0", "id": 17, "method": "tools/call",
        "params": {"name": "aw.tasks.get", "arguments": {"workspace_id": workspace, "task_id": task_id}},
    })).send());
    let reader = blocked_by(admin, pause_pid, "%FROM aw.tasks%").await;
    let revoke = tokio::spawn(
        hub.client
            .post(format!(
                "{}/v1/workspaces/{workspace}/credentials/{credential_id}/revoke",
                hub.base
            ))
            .header("X-AW-Version", "1.0")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .header("X-AW-CSRF", csrf)
            .json(&json!({"expected_revision": "1", "reason": "MCP authority regression"}))
            .send(),
    );
    blocked_by(admin, reader, "%workspace_clocks%FOR UPDATE%").await;
    pause.commit().await.unwrap();
    let revoked = revoke.await.unwrap().unwrap();
    assert_eq!(json_at(revoked, StatusCode::OK).await["status"], "revoked");
    match pending.await.unwrap() {
        Ok(mut response) => {
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get(header::CONTENT_LENGTH).is_none());
            assert!(response.chunk().await.is_err(), "no SDK bytes after revoke");
        }
        Err(error) => assert!(!error.is_timeout(), "the server must close promptly"),
    }
    denied(
        fixture.mcp().json(&json!({
            "jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": {"name": "aw.tasks.result", "arguments": result_args},
        })),
        StatusCode::UNAUTHORIZED,
        "invalid_credential",
    )
    .await;
}

async fn reported_error(fixture: &Fixture<'_>, id: u64, name: &str, args: &Value) -> String {
    let (envelope, request_id) = fixture
        .rpc(id, "tools/call", json!({"name": name, "arguments": args}))
        .await;
    let result = &envelope["result"];
    assert_eq!(result["isError"], true, "{name}: {envelope}");
    let payload = &result["structuredContent"];
    assert_eq!(payload["error"]["request_id"], request_id);
    assert!(payload.get("data").is_none());
    assert!(payload["error"].get("details").is_none());
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, *payload);
    payload["error"]["code"].as_str().unwrap().to_owned()
}

async fn distinct_task(fixture: &Fixture<'_>) -> String {
    let Fixture {
        hub,
        workspace,
        cookie,
        csrf,
        ..
    } = fixture;
    let send = |route: &str| {
        hub.client
            .post(format!("{}/v1/workspaces/{workspace}/{route}", hub.base))
            .header("X-AW-Version", "1.0")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, *cookie)
            .header("X-AW-CSRF", *csrf)
    };
    let project = send("projects").json(&json!({
        "name": "MCP separate accessible project", "visibility": "workspace", "review_policy": {}
    })).send().await.unwrap();
    let project = json_at(project, StatusCode::CREATED).await;
    let task = send("tasks")
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .json(&json!({
            "project_id": project["project_id"], "title": "MCP visible request target",
            "description": "Separate from the stored receipt target.", "priority": 0,
            "acceptance_criteria": ["no hidden metadata"]
        }))
        .send()
        .await
        .unwrap();
    json_at(task, StatusCode::CREATED).await["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn protected_error_scopes(fixture: &Fixture<'_>, original: &Value) {
    let workspace = Uuid::parse_str(fixture.workspace).unwrap();
    let project = Uuid::parse_str(fixture.project).unwrap();
    let operation = Uuid::parse_str(original["idempotency_key"].as_str().unwrap()).unwrap();
    let other_task = distinct_task(fixture).await;
    let mut changed = original.clone();
    changed["task_id"] = json!(other_task);
    let mut visible_state = changed.clone();
    visible_state["idempotency_key"] = json!(Uuid::new_v4());
    visible_state["body"]["expected_revision"] = json!("999");
    assert_eq!(
        reported_error(fixture, 21, "aw.tasks.claim", &visible_state).await,
        "revision_conflict"
    );
    assert_eq!(
        reported_error(fixture, 30, "aw.tasks.claim", &visible_state).await,
        "revision_conflict"
    );
    receipt_projection(fixture, &visible_state["idempotency_key"], &other_task).await;
    assert_eq!(
        reported_error(fixture, 22, "aw.tasks.claim", &changed).await,
        "idempotency_conflict"
    );

    let set_hidden = |hide: bool| {
        sqlx::query(
            "UPDATE aw.projects SET archived_at = CASE WHEN $3 THEN clock_timestamp() END
         WHERE workspace_id = $1 AND project_id = $2",
        )
        .bind(workspace)
        .bind(project)
        .bind(hide)
        .execute(fixture.admin)
    };
    set_hidden(true).await.unwrap();
    // The new requested task is visible, but the stored actor receipt refers
    // to another, now concealed task. Neither JSON representation reveals it.
    assert_eq!(
        reported_error(fixture, 23, "aw.tasks.claim", &changed).await,
        "not_found"
    );
    set_hidden(false).await.unwrap();

    let changed_rows = sqlx::query(
        "UPDATE aw.operations SET completed_at = clock_timestamp() - interval '2 minutes',
           result_expires_at = clock_timestamp() - interval '1 minute'
         WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3
           AND compacted_at IS NULL AND response_body IS NOT NULL",
    )
    .bind(workspace)
    .bind(Uuid::parse_str(fixture.agent).unwrap())
    .bind(operation)
    .execute(fixture.admin)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(changed_rows, 1);
    let read = json!({"workspace_id": fixture.workspace, "operation_id": operation});
    // The shared REST lookup may still find the overdue retained body. The
    // fixture selects the authorized expiry disposition before serializing.
    assert_eq!(
        reported_error(fixture, 34, "aw.operations.get", &read).await,
        "idempotency_expired"
    );
    set_hidden(true).await.unwrap();
    assert_eq!(
        reported_error(fixture, 35, "aw.operations.get", &read).await,
        "not_found"
    );
    set_hidden(false).await.unwrap();

    let compacted = sqlx::query(
        "UPDATE aw.operations SET
           compacted_at = clock_timestamp(), response_status = NULL, response_body = NULL
         WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id = $3",
    )
    .bind(workspace)
    .bind(Uuid::parse_str(fixture.agent).unwrap())
    .bind(operation)
    .execute(fixture.admin)
    .await
    .unwrap();
    assert_eq!(compacted.rows_affected(), 1);
    assert_eq!(
        reported_error(fixture, 24, "aw.operations.get", &read).await,
        "idempotency_expired"
    );
    assert_eq!(
        reported_error(fixture, 25, "aw.tasks.claim", original).await,
        "idempotency_expired"
    );

    // A retained tombstone still binds the key to its original descriptor.
    // An authorized mismatch has the same outcome before and after compaction.
    assert_eq!(
        reported_error(fixture, 29, "aw.tasks.claim", &changed).await,
        "idempotency_conflict"
    );

    set_hidden(true).await.unwrap();
    assert_eq!(
        reported_error(fixture, 26, "aw.operations.get", &read).await,
        "not_found"
    );
    assert_eq!(
        reported_error(fixture, 27, "aw.tasks.claim", original).await,
        "not_found"
    );
    assert_eq!(
        reported_error(fixture, 28, "aw.tasks.claim", &changed).await,
        "not_found"
    );
    set_hidden(false).await.unwrap();
}

async fn receipt_projection(fixture: &Fixture<'_>, rejected_key: &Value, task_id: &str) {
    let read = json!({"workspace_id": fixture.workspace, "operation_id": rejected_key});
    let receipt = fixture.tool(31, "aw.operations.get", read).await;
    assert_eq!(receipt["status"], "rejected");
    assert_eq!(receipt["target"]["id"], task_id);
    // Fixture::tool compares SDK text with structuredContent before returning.
    assert!(receipt.get("outcome_code").is_none());

    let rest = fixture
        .hub
        .client
        .get(format!(
            "{}/v1/workspaces/{}/operations/{}",
            fixture.hub.base,
            fixture.workspace,
            rejected_key.as_str().unwrap(),
        ))
        .bearer_auth(fixture.token)
        .header("X-AW-Version", "1.0")
        .send()
        .await
        .unwrap();
    let rest = json_at(rest, StatusCode::OK).await;
    assert_eq!(rest["status"], "rejected");
    assert_eq!(rest["outcome_code"], "revision_conflict");

    let non_task = Uuid::new_v4();
    let unsupported_task = Uuid::new_v4();
    let workspace = Uuid::parse_str(fixture.workspace).unwrap();
    let actor = Uuid::parse_str(fixture.agent).unwrap();
    for (operation, kind, target_type, target) in [
        (non_task, "createKnowledge", "knowledge", Uuid::new_v4()),
        (
            unsupported_task,
            "createTask",
            "task",
            Uuid::parse_str(task_id).unwrap(),
        ),
    ] {
        sqlx::query(
            "INSERT INTO aw.operations
                (workspace_id, actor_principal_id, operation_id, operation_kind, request_fingerprint,
                 target_type, target_id, outcome, response_status, response_body,
                 completed_at, result_expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'succeeded', 201, $8,
                     clock_timestamp(), clock_timestamp() + interval '1 minute')",
        )
        .bind(workspace)
        .bind(actor)
        .bind(operation)
        .bind(kind)
        .bind([0_u8; 32].as_slice())
        .bind(target_type)
        .bind(target)
        .bind(json!({}))
        .execute(fixture.admin)
        .await
        .unwrap();
    }

    for (id, operation) in [(32, Uuid::new_v4()), (33, non_task), (36, unsupported_task)] {
        let read = json!({"workspace_id": fixture.workspace, "operation_id": operation});
        assert_eq!(
            reported_error(fixture, id, "aw.operations.get", &read).await,
            "not_found"
        );
    }
    let compacted = sqlx::query(
        "UPDATE aw.operations SET completed_at = clock_timestamp() - interval '2 minutes',
           result_expires_at = clock_timestamp() - interval '1 minute',
           compacted_at = clock_timestamp(), response_status = NULL, response_body = NULL
         WHERE workspace_id = $1 AND actor_principal_id = $2 AND operation_id IN ($3, $4)",
    )
    .bind(workspace)
    .bind(actor)
    .bind(non_task)
    .bind(unsupported_task)
    .execute(fixture.admin)
    .await
    .unwrap();
    assert_eq!(compacted.rows_affected(), 2);
    for (id, operation) in [(37, non_task), (38, unsupported_task)] {
        let read = json!({"workspace_id": fixture.workspace, "operation_id": operation});
        assert_eq!(
            reported_error(fixture, id, "aw.operations.get", &read).await,
            "not_found"
        );
    }
}
