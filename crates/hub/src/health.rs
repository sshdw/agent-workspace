use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use aw_application::RuntimeReadiness;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

const VERSION: &str = "1.0";
const VERSION_HEADER: &str = "x-aw-version";
const REQUEST_ID_HEADER: &str = "x-request-id";

#[derive(Clone)]
struct HealthState<T> {
    datastore: T,
    request_ids: Arc<RequestIds>,
}

struct RequestIds {
    prefix: u64,
    sequence: AtomicU64,
}

impl RequestIds {
    fn new() -> Result<Self, &'static str> {
        let seed = getrandom::u64().map_err(|_| "could not initialize request IDs")?;
        Ok(Self {
            prefix: (seed & !0xf000) | 0x8000,
            sequence: AtomicU64::new(0),
        })
    }

    fn next(&self) -> String {
        // UUIDv8 with a random per-process prefix, RFC variant bits and local sequence.
        let high = self.prefix;
        let low = (self.sequence.fetch_add(1, Ordering::Relaxed) & 0x3fff_ffff_ffff_ffff)
            | 0x8000_0000_0000_0000;
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            high >> 32,
            (high >> 16) & 0xffff,
            high & 0xffff,
            low >> 48,
            low & 0xffff_ffff_ffff,
        )
    }
}

pub fn router<T: RuntimeReadiness>(datastore: T) -> Result<Router, &'static str> {
    let state = HealthState {
        datastore,
        request_ids: Arc::new(RequestIds::new()?),
    };
    Ok(Router::new()
        .route("/health/live", get(liveness::<T>))
        .route("/health/ready", get(readiness::<T>))
        .with_state(state))
}

async fn liveness<T: RuntimeReadiness>(
    State(state): State<HealthState<T>>,
    headers: HeaderMap,
) -> Response {
    let request_id = state.request_ids.next();
    match negotiate(&headers) {
        Ok(()) => health("up", &request_id),
        Err(error) => error.response(&request_id),
    }
}

async fn readiness<T: RuntimeReadiness>(
    State(state): State<HealthState<T>>,
    headers: HeaderMap,
) -> Response {
    let request_id = state.request_ids.next();
    if let Err(error) = negotiate(&headers) {
        return error.response(&request_id);
    }
    match state.datastore.check().await {
        Ok(()) => health("ready", &request_id),
        Err(_) => HealthError::ServiceUnavailable.response(&request_id),
    }
}

fn negotiate(headers: &HeaderMap) -> Result<(), HealthError> {
    let mut offered = headers.get_all(VERSION_HEADER).iter();
    let Some(version) = offered.next() else {
        return Ok(());
    };
    if offered.next().is_some() {
        return Err(HealthError::VersionInvalid);
    }
    let value = version.to_str().map_err(|_| HealthError::VersionInvalid)?;
    if value == VERSION {
        return Ok(());
    }
    let minor = value
        .strip_prefix("1.")
        .ok_or(HealthError::VersionInvalid)?;
    if minor.is_empty()
        || minor.len() > 6
        || minor.starts_with('0')
        || !minor.bytes().all(|digit| digit.is_ascii_digit())
    {
        return Err(HealthError::VersionInvalid);
    }
    Err(HealthError::VersionUnsupported)
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

fn health(status: &'static str, request_id: &str) -> Response {
    let mut response = with_headers(Json(Health { status }).into_response(), request_id);
    response
        .headers_mut()
        .insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
    response
}

enum HealthError {
    VersionInvalid,
    VersionUnsupported,
    ServiceUnavailable,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'static str,
    message: &'static str,
    request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<ErrorDetails>,
}

#[derive(Serialize)]
struct ErrorDetails {
    supported_versions: [&'static str; 1],
}

impl HealthError {
    fn response(self, request_id: &str) -> Response {
        let (status, code, message, details) = match self {
            Self::VersionInvalid => (
                StatusCode::BAD_REQUEST,
                "version_invalid",
                "The contract version header is malformed.",
                None,
            ),
            Self::VersionUnsupported => (
                StatusCode::NOT_ACCEPTABLE,
                "version_unsupported",
                "The requested contract version is unavailable.",
                Some(ErrorDetails {
                    supported_versions: [VERSION],
                }),
            ),
            Self::ServiceUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "Hub readiness is unavailable.",
                None,
            ),
        };
        let body = ErrorResponse {
            error: ErrorBody {
                code,
                message,
                request_id,
                details,
            },
        };
        let mut response = with_headers((status, Json(body)).into_response(), request_id);
        if status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

fn with_headers(mut response: Response, request_id: &str) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(request_id).expect("generated UUID is a valid header"),
    );
    response
}
