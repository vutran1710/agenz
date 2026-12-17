//! A local mock HTTP server that records requests and replays canned responses, plus
//! the error/cancellation/deadline battery every adapter runs.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_model::{
    AdapterKind, ChatRequest, ChatResponse, GatewayDecl, GatewayError, Map, Message, RunId, StepId, Value,
};
use agenz_ports::{Cx, LlmAdapter, TokenSink, TraceContext};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use futures::StreamExt;

/// A request the mock received.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// A response to replay.
#[derive(Clone, Debug)]
pub struct Canned {
    status: u16,
    headers: Vec<(String, String)>,
    chunks: Vec<String>,
    delay: Duration,
    stall: bool,
}

impl Canned {
    pub fn json(status: u16, body: Value) -> Self {
        Canned {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            chunks: vec![body.to_string()],
            delay: Duration::ZERO,
            stall: false,
        }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Canned {
            status,
            headers: vec![("content-type".into(), "text/plain".into())],
            chunks: vec![body.to_string()],
            delay: Duration::ZERO,
            stall: false,
        }
    }

    /// An SSE body, sent as one chunk per element.
    pub fn sse(chunks: &[&str]) -> Self {
        Canned {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            chunks: chunks.iter().map(|s| s.to_string()).collect(),
            delay: Duration::ZERO,
            stall: false,
        }
    }

    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    /// Wait before answering.
    pub fn delay(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }

    /// Send the chunks, then keep the body open forever.
    pub fn stall(mut self) -> Self {
        self.stall = true;
        self
    }
}

#[derive(Default)]
struct Shared {
    requests: Mutex<Vec<Recorded>>,
    responses: Mutex<VecDeque<Canned>>,
}

pub struct Mock {
    pub url: String,
    shared: Arc<Shared>,
}

impl Mock {
    pub async fn start() -> Mock {
        let shared = Arc::new(Shared::default());
        let app = axum::Router::new().fallback(handle).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Mock { url: format!("http://{addr}"), shared }
    }

    pub fn respond(&self, c: Canned) {
        self.shared.responses.lock().unwrap().push_back(c);
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.shared.requests.lock().unwrap().clone()
    }

    pub fn last(&self) -> Recorded {
        self.requests().pop().expect("no request received")
    }
}

async fn handle(State(s): State<Arc<Shared>>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
    s.requests.lock().unwrap().push(Recorded {
        method: method.to_string(),
        path: uri.path().to_string(),
        headers,
        body: json,
    });
    let canned = s.responses.lock().unwrap().pop_front();
    let Some(c) = canned else {
        return Response::builder().status(599).body(Body::from("no canned response")).unwrap();
    };
    if !c.delay.is_zero() {
        tokio::time::sleep(c.delay).await;
    }
    let mut b = Response::builder().status(c.status);
    for (k, v) in &c.headers {
        b = b.header(k, v);
    }
    let body = if c.stall {
        let chunks = c.chunks.into_iter().map(|s| Ok::<_, std::io::Error>(Bytes::from(s)));
        Body::from_stream(futures::stream::iter(chunks).chain(futures::stream::pending()))
    } else {
        Body::from(c.chunks.concat())
    };
    b.body(body).unwrap()
}

// ---------------------------------------------------------------------------------------

pub fn cx() -> Cx {
    Cx::new(RunId::new(), StepId::new("answer"))
}

pub fn traced_cx() -> Cx {
    let mut c = cx();
    c.trace = TraceContext { trace_id: "0af7651916cd43dd8448eb211c80319c".into(), span_id: "b7ad6b7169203331".into() };
    c
}

pub const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

pub fn decl(adapter: AdapterKind, config: Value) -> GatewayDecl {
    let Value::Object(config) = config else { panic!("config must be an object") };
    GatewayDecl { name: "gw".into(), adapter, config_src: Map::new(), config, handler: None }
}

pub fn req(model: &str) -> ChatRequest {
    ChatRequest { model: model.into(), messages: vec![Message::user("hello")], ..Default::default() }
}

/// A token sink that records every delta.
pub fn collector() -> (TokenSink, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    (Arc::new(move |t: &str| s.lock().unwrap().push(t.to_string())), seen)
}

/// SSE `data:` frames (OpenAI style).
pub fn data_frames(events: &[Value]) -> String {
    let mut s = String::new();
    for e in events {
        s.push_str(&format!("data: {e}\n\n"));
    }
    s
}

/// SSE `event:` + `data:` frames (Anthropic style), named after each event's `type`.
pub fn named_frames(events: &[Value]) -> String {
    let mut s = String::new();
    for e in events {
        s.push_str(&format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()));
    }
    s
}

/// One OpenAI-style frame with the text delta `"partial"`.
pub fn openai_partial() -> String {
    data_frames(&[
        serde_json::json!({"choices": [{"index": 0, "delta": {"content": "partial"}, "finish_reason": null}]}),
    ])
}

/// Anthropic frames up to the text delta `"partial"`.
pub fn anthropic_partial() -> String {
    use serde_json::json;
    named_frames(&[
        json!({"type": "message_start", "message": {"model": "m", "content": [], "usage": {"input_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial"}}),
    ])
}

pub fn openai_error(kind: &str, message: &str, _status: u16) -> Value {
    serde_json::json!({"error": {"message": message, "type": kind, "param": null, "code": null}})
}

pub fn anthropic_error(kind: &str, message: &str, _status: u16) -> Value {
    serde_json::json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_1"})
}

/// The error a failed call must end with.
#[derive(Debug)]
pub enum Expected {
    /// `Server` with this status and a message containing the text.
    Server(u16, &'static str),
    /// Any `RateLimited`.
    RateLimited,
    /// Any `Connection`.
    Connection,
}

impl Expected {
    pub fn check(&self, got: Result<ChatResponse, GatewayError>) {
        match (self, &got) {
            (Expected::Server(want, text), Err(GatewayError::Server { status, message, .. })) if status == want => {
                assert!(message.contains(text), "{message}")
            }
            (Expected::RateLimited, Err(GatewayError::RateLimited { .. })) => {}
            (Expected::Connection, Err(GatewayError::Connection(_))) => {}
            _ => panic!("expected {self:?}, got {got:?}"),
        }
    }
}

/// One scenario of the error / cancellation / deadline battery every adapter runs
/// (see [`error_battery_tests!`]).
#[derive(Clone, Copy, Debug)]
pub enum Battery {
    /// 429 with `Retry-After` in seconds.
    RateLimited,
    /// 429 with an HTTP-date `Retry-After`, while streaming.
    RateLimitedHttpDateStreaming,
    /// 500.
    ServerError,
    /// 503 with `Retry-After`, while streaming.
    OverloadedStreaming,
    /// 400.
    ClientError,
    /// A non-JSON error body keeps its text.
    NonJsonErrorBody,
    /// Cancellation while waiting for the response.
    CancelledWhileWaiting,
    /// Already cancelled: no request is sent.
    AlreadyCancelled,
    /// Cancellation mid-stream, after a first token.
    CancelledMidStream,
    /// Deadline while waiting for the response.
    DeadlineWhileWaiting,
    /// Deadline mid-stream.
    DeadlineMidStream,
    /// Deadline already past: no request is sent.
    DeadlinePassed,
}

/// Run one [`Battery`] scenario against `adapter`, served by `mock`.
///
/// `error_body(type, message, status)` builds the provider's error JSON; `first_event` is
/// one valid SSE frame with the text delta `"partial"`.
pub async fn error_battery(
    case: Battery,
    mock: &Mock,
    adapter: &dyn LlmAdapter,
    model: &str,
    error_body: fn(&str, &str, u16) -> Value,
    first_event: &str,
) {
    match case {
        Battery::RateLimited => {
            mock.respond(
                Canned::json(429, error_body("rate_limit_error", "slow down", 429)).header("retry-after", "7"),
            );
            match adapter.chat(req(model), &cx(), None).await {
                Err(GatewayError::RateLimited { retry_after, message }) => {
                    assert_eq!(retry_after, Some(Duration::from_secs(7)));
                    assert!(message.contains("slow down"), "{message}");
                }
                other => panic!("expected RateLimited, got {other:?}"),
            }
        }
        Battery::RateLimitedHttpDateStreaming => {
            mock.respond(
                Canned::json(429, error_body("rate_limit_error", "slow down", 429))
                    .header("retry-after", "Thu, 01 Jan 1970 00:00:00 GMT"),
            );
            let (sink, _) = collector();
            match adapter.chat(req(model), &cx(), Some(sink)).await {
                Err(GatewayError::RateLimited { retry_after, .. }) => assert_eq!(retry_after, Some(Duration::ZERO)),
                other => panic!("expected RateLimited, got {other:?}"),
            }
        }
        Battery::ServerError => {
            mock.respond(Canned::json(500, error_body("api_error", "boom", 500)));
            match adapter.chat(req(model), &cx(), None).await {
                Err(e @ GatewayError::Server { status: 500, retry_after: None, .. }) => {
                    assert!(e.to_string().contains("boom"), "{e}");
                    assert!(e.retryable());
                }
                other => panic!("expected Server 500, got {other:?}"),
            }
        }
        Battery::OverloadedStreaming => {
            mock.respond(Canned::json(503, error_body("overloaded_error", "busy", 503)).header("retry-after", "2"));
            let (sink, _) = collector();
            match adapter.chat(req(model), &cx(), Some(sink)).await {
                Err(GatewayError::Server { status: 503, retry_after, .. }) => {
                    assert_eq!(retry_after, Some(Duration::from_secs(2)))
                }
                other => panic!("expected Server 503, got {other:?}"),
            }
        }
        Battery::ClientError => {
            mock.respond(Canned::json(400, error_body("invalid_request_error", "bad field", 400)));
            match adapter.chat(req(model), &cx(), None).await {
                Err(e @ GatewayError::Client { status: 400, .. }) => {
                    assert!(e.to_string().contains("bad field"), "{e}");
                    assert!(!e.retryable());
                }
                other => panic!("expected Client 400, got {other:?}"),
            }
        }
        Battery::NonJsonErrorBody => {
            mock.respond(Canned::text(502, "upstream exploded"));
            match adapter.chat(req(model), &cx(), None).await {
                Err(GatewayError::Server { status: 502, message, .. }) => assert_eq!(message, "upstream exploded"),
                other => panic!("expected Server 502, got {other:?}"),
            }
        }
        Battery::CancelledWhileWaiting => {
            mock.respond(Canned::json(200, Value::Null).delay(Duration::from_secs(30)));
            let c = cx();
            let token = c.cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                token.cancel();
            });
            let t0 = Instant::now();
            assert_eq!(adapter.chat(req(model), &c, None).await, Err(GatewayError::Cancelled));
            assert!(t0.elapsed() < Duration::from_secs(5));
        }
        Battery::AlreadyCancelled => {
            let before = mock.requests().len();
            let c = cx();
            c.cancel.cancel();
            assert_eq!(adapter.chat(req(model), &c, None).await, Err(GatewayError::Cancelled));
            assert_eq!(mock.requests().len(), before);
        }
        Battery::CancelledMidStream => {
            mock.respond(Canned::sse(&[first_event]).stall());
            let c = cx();
            let token = c.cancel.clone();
            let (sink, seen) = collector();
            let seen2 = seen.clone();
            tokio::spawn(async move {
                for _ in 0..200 {
                    if !seen2.lock().unwrap().is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                token.cancel();
            });
            let t0 = Instant::now();
            assert_eq!(adapter.chat(req(model), &c, Some(sink)).await, Err(GatewayError::Cancelled));
            assert!(t0.elapsed() < Duration::from_secs(5));
            assert_eq!(*seen.lock().unwrap(), vec!["partial".to_string()]);
        }
        Battery::DeadlineWhileWaiting => {
            mock.respond(Canned::json(200, Value::Null).delay(Duration::from_secs(30)));
            let mut c = cx();
            c.deadline = Some(Instant::now() + Duration::from_millis(200));
            let t0 = Instant::now();
            assert_eq!(adapter.chat(req(model), &c, None).await, Err(GatewayError::Timeout));
            assert!(t0.elapsed() < Duration::from_secs(5));
        }
        Battery::DeadlineMidStream => {
            mock.respond(Canned::sse(&[first_event]).stall());
            let mut c = cx();
            c.deadline = Some(Instant::now() + Duration::from_millis(300));
            let (sink, _) = collector();
            assert_eq!(adapter.chat(req(model), &c, Some(sink)).await, Err(GatewayError::Timeout));
        }
        Battery::DeadlinePassed => {
            let before = mock.requests().len();
            let mut c = cx();
            c.deadline = Some(Instant::now());
            assert_eq!(adapter.chat(req(model), &c, None).await, Err(GatewayError::Timeout));
            assert_eq!(mock.requests().len(), before);
        }
    }
}

/// Defines the async `#[rstest]` test `$name`, with one case per [`Battery`] scenario, each
/// against a fresh [`Mock`]. `$setup` maps that mock to
/// `(adapter, model, error_body, first_event)`, as [`error_battery`] takes them.
macro_rules! error_battery_tests {
    ($name:ident, $setup:expr) => {
        #[::rstest::rstest]
        #[case::rate_limited(Battery::RateLimited)]
        #[case::rate_limited_http_date_streaming(Battery::RateLimitedHttpDateStreaming)]
        #[case::server_error(Battery::ServerError)]
        #[case::overloaded_streaming(Battery::OverloadedStreaming)]
        #[case::client_error(Battery::ClientError)]
        #[case::non_json_error_body(Battery::NonJsonErrorBody)]
        #[case::cancelled_while_waiting(Battery::CancelledWhileWaiting)]
        #[case::already_cancelled(Battery::AlreadyCancelled)]
        #[case::cancelled_mid_stream(Battery::CancelledMidStream)]
        #[case::deadline_while_waiting(Battery::DeadlineWhileWaiting)]
        #[case::deadline_mid_stream(Battery::DeadlineMidStream)]
        #[case::deadline_passed(Battery::DeadlinePassed)]
        #[tokio::test]
        async fn $name(#[case] case: Battery) {
            let mock = Mock::start().await;
            let (adapter, model, error_body, first_event) = ($setup)(&mock);
            error_battery(case, &mock, adapter.as_ref(), model, error_body, &first_event).await;
        }
    };
}
pub(crate) use error_battery_tests;
