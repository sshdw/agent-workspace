//! `aw quota` calls the Hub quota API. It does not probe a provider.

use serde_json::{Value, json};

pub struct QuotaRequest {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub idempotency_key: Option<String>,
}

pub fn list_pools(workspace: &str) -> QuotaRequest {
    QuotaRequest {
        method: "GET",
        path: format!("/v1/workspaces/{workspace}/quota/pools"),
        body: None,
        idempotency_key: None,
    }
}

pub fn dashboard(workspace: &str, pool: &str) -> QuotaRequest {
    QuotaRequest {
        method: "GET",
        path: format!("/v1/workspaces/{workspace}/quota/pools/{pool}"),
        body: None,
        idempotency_key: None,
    }
}

pub fn report(
    workspace: &str,
    pool: &str,
    idempotency_key: &str,
    payload: &str,
) -> Result<QuotaRequest, &'static str> {
    let body: Value = serde_json::from_str(payload).map_err(|_| "payload_invalid")?;
    if !body.is_object() {
        return Err("payload_invalid");
    }
    let mut body = body;
    if let Some(object) = body.as_object_mut() {
        object.insert("pool_id".to_owned(), json!(pool));
    }
    Ok(QuotaRequest {
        method: "POST",
        path: format!("/v1/workspaces/{workspace}/quota/pools/{pool}/observations"),
        body: Some(body),
        idempotency_key: Some(idempotency_key.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_rejects_a_non_object_payload() {
        assert!(report("workspace", "pool", "key", "[]").is_err());
        assert!(report("workspace", "pool", "key", "1").is_err());
        let request = report(
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "33333333-3333-4333-8333-333333333333",
            r#"{"metric":"tokens"}"#,
        )
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.body.unwrap()["pool_id"],
            "22222222-2222-4222-8222-222222222222"
        );
    }
}
