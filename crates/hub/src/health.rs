use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use aw_application::RuntimeReadiness;

use aw_persistence::{
    PostgresReadiness, artifact::ArtifactAdapter, git::GitAdapter, identity::IdentityAdapter,
    knowledge::KnowledgeAdapter, quota::QuotaAdapter, review::ReviewAdapter, task::TaskAdapter,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;

use crate::config::IdentitySettings;

pub const VERSION: &str = "1.0";
pub const VERSION_HEADER: &str = "x-aw-version";
pub const REQUEST_ID_HEADER: &str = "x-request-id";
const PROBE_WINDOW: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct HubState {
    pub datastore: PostgresReadiness,
    pub identity: IdentitySettings,
    pub store: IdentityAdapter,
    pub tasks: TaskAdapter,
    pub knowledge: KnowledgeAdapter,
    pub artifacts: ArtifactAdapter,
    pub quota: QuotaAdapter,
    pub git: GitAdapter,
    pub reviews: ReviewAdapter,
    probes: Arc<Probes>,
}

struct Probes {
    request_ids: RequestIds,
    live: ProbeAdmission,
    ready: ProbeAdmission,
}

struct ProbeAdmission {
    requests_per_window: usize,
    max_active: usize,
    usage: Mutex<ProbeUsage>,
}

struct ProbeUsage {
    window_start: Instant,
    requests: usize,
    active: usize,
}

struct ProbePermit<'a>(&'a ProbeAdmission);

impl ProbeAdmission {
    fn new(requests_per_window: usize, max_active: usize, now: Instant) -> Self {
        Self {
            requests_per_window,
            max_active,
            usage: Mutex::new(ProbeUsage {
                window_start: now,
                requests: 0,
                active: 0,
            }),
        }
    }

    fn try_enter(&self, now: Instant) -> Option<ProbePermit<'_>> {
        let mut usage = self.usage.lock().ok()?;
        if now.saturating_duration_since(usage.window_start) >= PROBE_WINDOW {
            usage.window_start = now;
            usage.requests = 0;
        }
        if usage.requests >= self.requests_per_window || usage.active >= self.max_active {
            return None;
        }
        usage.requests += 1;
        usage.active += 1;
        Some(ProbePermit(self))
    }
}

impl Drop for ProbePermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut usage) = self.0.usage.lock() {
            usage.active -= 1;
        }
    }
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

pub fn new_state(
    datastore: PostgresReadiness,
    identity: IdentitySettings,
    artifact_root: Option<PathBuf>,
) -> Result<HubState, &'static str> {
    let now = Instant::now();
    let pool = datastore.pool();
    let store = IdentityAdapter::new(pool.clone());
    let tasks = TaskAdapter::new(pool.clone()).with_artifact_root(artifact_root.clone());
    let knowledge = KnowledgeAdapter::new(pool.clone());
    let quota = QuotaAdapter::new(pool.clone());
    let git = GitAdapter::new(pool.clone());
    let reviews = ReviewAdapter::new(pool.clone());
    let artifacts = ArtifactAdapter::new(pool, artifact_root);
    Ok(HubState {
        datastore,
        identity,
        store,
        tasks,
        knowledge,
        artifacts,
        quota,
        git,
        reviews,
        probes: Arc::new(Probes {
            request_ids: RequestIds::new()?,
            live: ProbeAdmission::new(120, 16, now),
            ready: ProbeAdmission::new(30, 4, now),
        }),
    })
}

pub fn health_routes() -> Router<HubState> {
    Router::new()
        .route("/health/live", get(liveness))
        .route("/health/ready", get(readiness))
}

pub fn request_id(state: &HubState) -> String {
    state.probes.request_ids.next()
}

async fn liveness(State(state): State<HubState>, headers: HeaderMap) -> Response {
    let request_id = state.probes.request_ids.next();
    let Some(_permit) = state.probes.live.try_enter(Instant::now()) else {
        return HealthError::RateLimited.response(&request_id);
    };
    match negotiate(&headers) {
        Ok(()) => health("up", &request_id),
        Err(error) => error.response(&request_id),
    }
}

async fn readiness(State(state): State<HubState>, headers: HeaderMap) -> Response {
    let request_id = state.probes.request_ids.next();
    let Some(_permit) = state.probes.ready.try_enter(Instant::now()) else {
        return HealthError::RateLimited.response(&request_id);
    };
    if let Err(error) = negotiate(&headers) {
        return error.response(&request_id);
    }
    match state.datastore.check().await {
        Ok(()) => health("ready", &request_id),
        Err(_) => HealthError::ServiceUnavailable.response(&request_id),
    }
}

pub fn negotiate(headers: &HeaderMap) -> Result<(), HealthError> {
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

pub enum HealthError {
    VersionInvalid,
    VersionUnsupported,
    RateLimited,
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
    pub fn response(self, request_id: &str) -> Response {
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
            Self::RateLimited => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "The health probe request limit was reached.",
                None,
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
        if matches!(
            status,
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS
        ) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

pub fn with_headers(mut response: Response, request_id: &str) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(request_id).expect("generated UUID is a valid header"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_admission_limits_concurrency_and_rate_independently() {
        let now = Instant::now();
        let probe = ProbeAdmission::new(2, 1, now);
        let first = probe.try_enter(now).unwrap();
        assert!(probe.try_enter(now).is_none());
        drop(first);
        assert!(probe.try_enter(now).is_some());
        assert!(probe.try_enter(now).is_none());
        assert!(probe.try_enter(now + PROBE_WINDOW).is_some());
    }
}
