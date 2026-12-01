//! Hub HTTP calls for the runnerless task smoke. The bearer stays in a header.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;

pub struct HubClient {
    http: reqwest::Client,
    base: String,
}

pub struct Call {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub idempotency_key: Option<String>,
}

pub struct HubResponse {
    pub status: u16,
    pub body: String,
}

impl HubClient {
    pub fn new(base: String, bearer: &str) -> Result<Self, &'static str> {
        if bearer.len() != 64
            || !bearer
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err("the bearer credential is not a Hub token");
        }
        let mut headers = HeaderMap::new();
        let mut authorization = HeaderValue::from_str(&format!("Bearer {bearer}"))
            .map_err(|_| "the bearer credential is not a header value")?;
        authorization.set_sensitive(true);
        headers.insert(AUTHORIZATION, authorization);
        headers.insert("x-aw-version", HeaderValue::from_static("1.0"));
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .build()
            .map_err(|_| "the HTTP client could not be built")?;
        Ok(Self { http, base })
    }

    pub async fn call(&self, call: Call) -> Result<HubResponse, &'static str> {
        let url = format!("{}{}", self.base.trim_end_matches('/'), call.path);
        let mut request = match call.method {
            "GET" => self.http.get(url),
            "POST" => self.http.post(url),
            _ => return Err("the command method is unsupported"),
        };
        if call.body.is_some() {
            request = request.header(CONTENT_TYPE, "application/json");
        }
        if let Some(key) = call.idempotency_key {
            request = request.header("idempotency-key", key);
        }
        if let Some(body) = call.body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|_| "the Hub request failed")?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|_| "the Hub response was incomplete")?;
        Ok(HubResponse { status, body })
    }
}

pub fn exit_code(status: u16) -> i32 {
    match status {
        200..=299 => 0,
        401 | 403 => 3,
        429 | 503 => 5,
        _ => 4,
    }
}
