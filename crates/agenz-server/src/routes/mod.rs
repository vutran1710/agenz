//! The HTTP layer: axum routers, the auth and metrics middleware, request plumbing
//! (body cap, JSON, problems) and SSE. Wire formats come from [`crate::protocols`].

mod a2a;
mod agui;
mod middleware;
mod ops;
mod rest;

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures::Stream;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::auth::{Authenticator, Principal};
use crate::config::ProtocolsConfig;
use crate::metrics::Metrics;
use crate::protocols::problem::{self, Problem};
use crate::registry::{Registry, ServedAgent};
use crate::runs::{InvocationError, Rejected, ResumeError, Supervisor};
use agenz::{RunId, RunInput};

/// Settings the handlers need.
#[derive(Clone, Debug)]
pub struct Settings {
    pub protocols: ProtocolsConfig,
    pub public_url: Option<String>,
    pub max_body: usize,
    pub max_wait: Duration,
    pub retry_after_secs: u64,
    pub public_agent_cards: bool,
    /// JWT claims passed to runs as `$context` (`context_from_token`).
    pub context_from_token: Vec<String>,
}

/// Everything a handler can reach.
pub struct AppState {
    pub registry: Arc<Registry>,
    pub supervisor: Arc<Supervisor>,
    pub auth: Arc<Authenticator>,
    pub metrics: Arc<Metrics>,
    pub settings: Settings,
}

/// The server's router.
pub fn router(state: Arc<AppState>) -> Router {
    let s = &state.settings;
    let mut api: Router<Arc<AppState>> = Router::new().merge(ops::authed_routes());
    let mut public: Router<Arc<AppState>> = ops::public_routes();
    if s.protocols.rest {
        api = api.merge(rest::routes());
    }
    if s.protocols.agui {
        api = api.merge(agui::routes());
    }
    if s.protocols.a2a {
        api = api.merge(a2a::rpc_routes());
        if s.public_agent_cards {
            public = public.merge(a2a::card_routes());
        } else {
            api = api.merge(a2a::card_routes());
        }
    }
    let api = api.layer(axum::middleware::from_fn_with_state(state.clone(), middleware::require_auth));
    public
        .merge(api)
        .fallback(ops::not_found)
        .method_not_allowed_fallback(ops::method_not_allowed)
        .layer(axum::middleware::from_fn_with_state(state.clone(), middleware::track))
        .layer(DefaultBodyLimit::max(state.settings.max_body))
        .with_state(state)
}

/// A problem as an HTTP response.
pub struct ProblemResponse(pub Problem);

impl From<Problem> for ProblemResponse {
    fn from(p: Problem) -> Self {
        ProblemResponse(p)
    }
}

impl IntoResponse for ProblemResponse {
    fn into_response(self) -> Response {
        let p = self.0;
        let status = StatusCode::from_u16(p.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut resp = (status, p.body().to_string()).into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(problem::CONTENT_TYPE));
        if let Some(secs) = p.retry_after {
            h.insert(header::RETRY_AFTER, HeaderValue::from(secs));
        }
        if p.status == 401 {
            h.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"agenz\""));
        }
        resp
    }
}

pub type HandlerResult = Result<Response, ProblemResponse>;

/// A JSON response.
pub fn json(status: StatusCode, v: &Value) -> Response {
    let mut resp = (status, v.to_string()).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Read a JSON body (empty means `null`).
pub fn read_json(body: Result<Bytes, BytesRejection>, max: usize) -> Result<Value, Problem> {
    let bytes = read_bytes(body, max)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|e| Problem::invalid_json(e.to_string()))
}

pub fn read_bytes(body: Result<Bytes, BytesRejection>, max: usize) -> Result<Bytes, Problem> {
    body.map_err(|rej| {
        if rej.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Problem::too_large(max)
        } else {
            Problem::bad_request(rej.body_text())
        }
    })
}

/// A query flag (`?async`, `?async=true`).
pub fn flag(q: &HashMap<String, String>, name: &str) -> bool {
    crate::protocols::rest::flag(q.get(name).map(String::as_str))
}

/// Cancels an invocation when dropped while armed: a client that disconnects from a
/// non-detached run cancels it.
pub struct CancelGuard(Option<CancellationToken>);

impl CancelGuard {
    pub fn new(token: &CancellationToken, armed: bool) -> Self {
        CancelGuard(armed.then(|| token.clone()))
    }

    pub fn none() -> Self {
        CancelGuard(None)
    }

    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.cancel();
        }
    }
}

/// An SSE response over `events`, keeping `guard` alive as long as the stream.
pub fn sse<S>(events: S, guard: CancelGuard) -> Response
where
    S: Stream<Item = Event> + Send + 'static,
{
    use futures::StreamExt;
    let stream = events.map(move |e| {
        let _keep = &guard;
        Ok::<_, Infallible>(e)
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response()
}

impl AppState {
    /// The served agent `name`, if the principal may use it.
    pub fn served(&self, principal: &Principal, name: &str) -> Result<Arc<ServedAgent>, Problem> {
        let served = self.registry.get(name).ok_or_else(|| Problem::unknown_agent(name))?;
        if !principal.allows(name) {
            return Err(Problem::forbidden_agent(name));
        }
        Ok(served.clone())
    }

    /// Find a run and its agent. Runs of agents the principal may not use are reported
    /// as unknown.
    pub async fn locate_run(&self, principal: &Principal, raw: &str) -> Result<(RunId, Arc<ServedAgent>), Problem> {
        let run_id = RunId::parse(raw).map_err(|_| Problem::unknown_run(raw))?;
        let name = match self.supervisor.entry(run_id) {
            Some(e) => Some(e.agent.clone()),
            None => self
                .registry
                .agent_of_run(run_id)
                .await
                .map_err(|e| Problem::new(503, "store-unavailable", "The checkpoint store failed", e.to_string()))?
                .map(|a| a.name.clone()),
        };
        let served = name.filter(|n| principal.allows(n)).and_then(|n| self.registry.get(&n).cloned());
        served.map(|s| (run_id, s)).ok_or_else(|| Problem::unknown_run(raw))
    }

    /// A new run's input: the text, and the request's context merged with the caller's
    /// token claims (`context_from_token`; the claims win).
    pub fn run_input(&self, principal: &Principal, input: String, context: Map<String, Value>) -> RunInput {
        RunInput::new(input).with_context(principal.run_context(context, &self.settings.context_from_token))
    }

    pub fn rejected(&self, r: Rejected) -> Problem {
        match r {
            Rejected::Full => Problem::too_many_runs(self.settings.retry_after_secs),
            Rejected::Draining => Problem::draining(self.settings.retry_after_secs),
        }
    }

    /// The external base URL (`https://host`), from config or the request headers.
    pub fn base_url(&self, headers: &HeaderMap) -> String {
        if let Some(u) = &self.settings.public_url {
            return u.trim_end_matches('/').to_string();
        }
        let get = |h: &str| {
            headers.get(h).and_then(|v| v.to_str().ok()).map(|s| s.split(',').next().unwrap_or("").trim().to_string())
        };
        let proto = get("x-forwarded-proto").filter(|p| p == "https" || p == "http").unwrap_or_else(|| "http".into());
        let host = get("x-forwarded-host")
            .or_else(|| get("host"))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "localhost".into());
        format!("{proto}://{host}")
    }
}

/// The problem for an invocation that produced no result.
pub fn invocation_problem(e: &InvocationError) -> Problem {
    match e {
        InvocationError::Engine(e) => Problem::from_engine(e),
        InvocationError::Other(m) => Problem::internal(m.clone()),
    }
}

pub fn resume_problem(e: &ResumeError) -> Problem {
    match e {
        ResumeError::Busy => {
            Problem::conflict("run-busy", "The run is running", "another invocation of this run is in flight")
        }
        ResumeError::Failed(e) => invocation_problem(e),
    }
}
