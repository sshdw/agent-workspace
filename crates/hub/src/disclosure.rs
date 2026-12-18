//! The HTTP consumer's demand for a frame is the only place we can disclose data.
//! Never put pre-authorized bytes on a producer channel or retain a read guard
//! until a second poll. Hyper may apply backpressure indefinitely between calls.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use aw_application::task::TaskFailure;
use aw_persistence::task::disclosure::Disclosure;
#[cfg(any(test, all(feature = "mcp-http-test", debug_assertions)))]
use aw_persistence::task::disclosure::PreparedEvents;
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, header},
    response::Response,
};
use http_body::Frame;

pub const MAX_JSON: usize = 1024 * 1024;
#[cfg(any(test, all(feature = "mcp-http-test", debug_assertions)))]
const MAX_EVENT: usize = 64 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

type Decision = Poll<Option<Result<Frame<Bytes>, io::Error>>>;
type Check = Pin<Box<dyn Future<Output = Decision> + Send>>;

struct FencedBody {
    disclosure: Arc<Disclosure>,
    pending: std::vec::IntoIter<Bytes>,
    checking: Option<Check>,
}

impl http_body::Body for FencedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Decision {
        if self.checking.is_none() {
            let Some(chunk) = self.pending.next() else {
                return Poll::Ready(None);
            };
            let disclosure = self.disclosure.clone();
            self.checking = Some(Box::pin(async move {
                // The irrevocable acceptance decision is this poll's Ready(frame).
                // The closure runs synchronously inside the DB fence. Only DB work
                // can suspend. Nothing awaits or enqueues bytes after acceptance.
                let frame = Frame::data(chunk);
                let accept = || Poll::Ready(Some(Ok(frame)));
                // This timer bounds a continuously polled request. Persistence
                // separately bounds the transaction even if polling stops.
                match tokio::time::timeout(CHECK_TIMEOUT, disclosure.handoff(accept)).await {
                    Ok(Ok(decision)) => decision,
                    _ => Poll::Ready(Some(Err(io::Error::other(
                        "protected response unavailable",
                    )))),
                }
            }));
        }
        let check = self.checking.as_mut().expect("one check per pending frame");
        let decision = ready!(check.as_mut().poll(cx));
        self.checking = None;
        if matches!(decision, Poll::Ready(Some(Err(_)))) {
            // Discard every unsent frame, including on timeout or datastore failure.
            self.pending = Vec::new().into_iter();
        }
        decision
    }
}

fn response(disclosure: Disclosure, chunks: Vec<Bytes>, media: &'static str) -> Response {
    // Rebuild metadata. No protected SDK headers, size hint or Content-Length
    // may escape before body demand. The caller adds only public request metadata.
    let mut response = Response::new(Body::new(FencedBody {
        disclosure: Arc::new(disclosure),
        pending: chunks.into_iter(),
        checking: None,
    }));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// A REST collection is one complete JSON document, not a JSON-RPC envelope.
/// Bound the individual handoffs, never truncate the list or its continuation.
pub fn page_json(disclosure: Disclosure, mut bytes: Bytes) -> Response {
    const CHUNK: usize = 256 * 1024;
    let mut frames = Vec::new();
    while !bytes.is_empty() {
        frames.push(bytes.split_to(bytes.len().min(CHUNK)));
    }
    response(disclosure, frames, "application/json")
}

/// Accept the entire bounded JSON-RPC envelope as one frame, including both
/// structuredContent and its text representation.
pub fn json(disclosure: Disclosure, bytes: Bytes) -> Result<Response, TaskFailure> {
    if bytes.is_empty() || bytes.len() > MAX_JSON {
        return Err(TaskFailure::Unavailable);
    }
    Ok(response(disclosure, vec![bytes], "application/json"))
}

/// One bounded, pre-projected task batch. Intentionally unmounted until live
/// replay and confidential cursor support are independently approved.
#[cfg(any(test, all(feature = "mcp-http-test", debug_assertions)))]
pub fn event_stream(prepared: PreparedEvents) -> Result<Response, TaskFailure> {
    let mut chunks = Vec::new();
    let mut total = 0;
    for (cursor, event) in prepared.events {
        if cursor.is_empty() || cursor.contains(['\0', '\r', '\n']) {
            return Err(TaskFailure::Cursor);
        }
        let payload = serde_json::to_string(&event).map_err(|_| TaskFailure::Unavailable)?;
        let frame = format!("event: aw.event\nid: {cursor}\ndata: {payload}\n\n");
        total += frame.len();
        if frame.len() > MAX_EVENT || total > MAX_JSON {
            return Err(TaskFailure::PayloadTooLarge);
        }
        chunks.push(Bytes::from(frame));
    }
    Ok(response(prepared.disclosure, chunks, "text/event-stream"))
}
