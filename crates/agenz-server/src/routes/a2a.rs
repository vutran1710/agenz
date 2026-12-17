//! A2A: the Agent Card at `GET /a2a/{agent}/.well-known/agent-card.json` and the
//! JSON-RPC binding at `POST /a2a/{agent}`.
//!
//! A2A tasks are detached from the connection: a client that disconnects from a blocking
//! `SendMessage` or a `SendStreamingMessage` does not cancel the task (use
//! `CancelTask`), since the task stays addressable with `GetTask`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use super::{AppState, CancelGuard, ProblemResponse, json, now_ms, read_bytes, sse};
use crate::auth::Principal;
use crate::protocols::a2a::{self, CardSecurity, Method, RpcError};
use crate::protocols::problem::Problem;
use crate::registry::ServedAgent;
use crate::runs::{CancelOutcome, Invocation, InvocationError, Phase, Rejected, ResumeError, Subscription, Until};
use agenz::{EngineError, RunId, RunStatus};

pub fn card_routes() -> Router<Arc<AppState>> {
    Router::new().route("/a2a/{agent}/.well-known/agent-card.json", get(card))
}

pub fn rpc_routes() -> Router<Arc<AppState>> {
    Router::new().route("/a2a/{agent}", post(rpc))
}

async fn card(
    State(st): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Path(agent): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ProblemResponse> {
    let served = st.registry.get(&agent).ok_or_else(|| Problem::unknown_agent(&agent))?;
    if let Some(Extension(p)) = principal
        && !p.allows(&agent)
    {
        return Err(Problem::forbidden_agent(&agent).into());
    }
    let url = format!("{}/a2a/{agent}", st.base_url(&headers));
    let sec = CardSecurity { api_key: st.auth.has_api_keys(), jwt_issuer: st.auth.jwt_issuer().map(str::to_string) };
    let card = a2a::agent_card(
        served.program(),
        &url,
        &served.input_schema,
        &served.output_schema,
        served.text_input.is_some(),
        &sec,
    );
    let mut resp = json(StatusCode::OK, &card);
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=300"));
    Ok(resp)
}

/// A JSON-RPC response with HTTP 200.
fn rpc_ok(id: &Value, result: Value) -> Response {
    json(StatusCode::OK, &a2a::success(id, result))
}

/// A JSON-RPC error response; overload and drain errors also set the HTTP status.
fn rpc_err(id: &Value, e: &RpcError, http: StatusCode, retry_after: Option<u64>) -> Response {
    let mut resp = json(http, &a2a::failure(id, e));
    if let Some(s) = retry_after {
        resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s));
    }
    resp
}

/// A method failure: the JSON-RPC error plus HTTP status hints.
struct Fail(RpcError, StatusCode, Option<u64>);

impl From<RpcError> for Fail {
    fn from(e: RpcError) -> Self {
        Fail(e, StatusCode::OK, None)
    }
}

type RpcResult = Result<Response, Fail>;

async fn rpc(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(agent): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let served = match st.served(&p, &agent) {
        Ok(s) => s,
        Err(pr) => return ProblemResponse(pr).into_response(),
    };
    let bytes = match read_bytes(body, st.settings.max_body) {
        Ok(b) => b,
        Err(pr) => return ProblemResponse(pr).into_response(),
    };
    let call = match a2a::parse_rpc(&bytes) {
        Ok(c) => c,
        Err((id, e)) => return rpc_err(&id, &e, StatusCode::OK, None),
    };
    let version =
        headers.get("a2a-version").and_then(|v| v.to_str().ok()).or_else(|| q.get("A2A-Version").map(String::as_str));
    if let Err(e) = a2a::check_version(version) {
        return rpc_err(&call.id, &e, StatusCode::OK, None);
    }
    let id = call.id.clone();
    let res = match a2a::method(&call.method) {
        Err(e) => Err(e.into()),
        Ok(Method::SendMessage) => send(&st, &p, served, &call.id, &call.params, false).await,
        Ok(Method::SendStreamingMessage) => send(&st, &p, served, &call.id, &call.params, true).await,
        Ok(Method::GetTask) => get_task(&st, &p, &served, &call.id, &call.params).await,
        Ok(Method::CancelTask) => cancel_task(&st, &p, &served, &call.id, &call.params).await,
    };
    res.unwrap_or_else(|Fail(e, status, retry)| rpc_err(&id, &e, status, retry))
}

fn admission_fail(st: &AppState, r: Rejected) -> Fail {
    let secs = st.settings.retry_after_secs;
    match r {
        Rejected::Full => Fail(
            RpcError::overloaded("every run slot and the run queue are full; retry later"),
            StatusCode::TOO_MANY_REQUESTS,
            Some(secs),
        ),
        Rejected::Draining => {
            Fail(RpcError::overloaded("the server is shutting down"), StatusCode::SERVICE_UNAVAILABLE, Some(secs))
        }
    }
}

fn engine_fail(e: &InvocationError) -> Fail {
    match e {
        InvocationError::Engine(EngineError::InvalidAnswer { key, message }) => {
            RpcError::invalid_params(format!("invalid answer for `{key}`: {message}")).into()
        }
        InvocationError::Engine(EngineError::InvalidInput(m)) => {
            RpcError::invalid_params(format!("invalid input: {m}")).into()
        }
        InvocationError::Engine(EngineError::NotPaused { status, .. }) => {
            RpcError::unsupported(format!("the task is {status}, not waiting for input")).into()
        }
        InvocationError::Engine(EngineError::UnknownRun(id)) => RpcError::task_not_found(&id.to_string()).into(),
        other => RpcError::internal(other.to_string()).into(),
    }
}

/// The run behind a task id, if it belongs to this agent and the principal may use it.
async fn locate(st: &AppState, p: &Principal, served: &ServedAgent, raw: &str) -> Result<RunId, Fail> {
    match st.locate_run(p, raw).await {
        Ok((run_id, owner)) if owner.name == served.name => Ok(run_id),
        Ok(_) | Err(Problem { status: 404, .. }) => Err(RpcError::task_not_found(raw).into()),
        Err(pr) => Err(RpcError::internal(pr.detail).into()),
    }
}

fn context_of(st: &AppState, run_id: RunId) -> String {
    st.supervisor.entry(run_id).and_then(|e| e.context_id()).unwrap_or_else(|| run_id.to_string())
}

async fn send(
    st: &Arc<AppState>,
    p: &Principal,
    served: Arc<ServedAgent>,
    id: &Value,
    params: &Value,
    streaming: bool,
) -> RpcResult {
    let msg = a2a::parse_send(params)?;
    let (inv, ctx) = match &msg.task_id {
        None => {
            let input = a2a::start_input(&msg.content, served.text_input.as_deref(), &served.name)?;
            let input =
                served.agent.engine().validate_input(input).map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let ticket = st.supervisor.reserve(&served.name).map_err(|r| admission_fail(st, r))?;
            let inv = st.supervisor.start(served.clone(), input, ticket, msg.context_id.clone());
            let ctx = msg.context_id.clone().unwrap_or_else(|| inv.run_id().to_string());
            inv.entry.set_context_id(&ctx);
            (inv, ctx)
        }
        Some(tid) => {
            let run_id = locate(st, p, &served, tid).await?;
            let ctx = context_of(st, run_id);
            if let Some(c) = &msg.context_id
                && c != &ctx
            {
                return Err(RpcError::invalid_params(format!(
                    "contextId `{c}` does not match the task's context `{ctx}`"
                ))
                .into());
            }
            if let Some(e) = st.supervisor.entry(run_id)
                && e.is_active()
            {
                e.wait_idle(Duration::from_secs(1)).await;
            }
            let current = st.supervisor.get(&served, run_id).await.map_err(|e| engine_fail(&e))?;
            let current = current.ok_or_else(|| RpcError::task_not_found(tid))?;
            if current.status.is_terminal() {
                return Err(RpcError::unsupported(format!(
                    "the task is in terminal state {}",
                    a2a::task_state(&current)
                ))
                .into());
            }
            if current.status != RunStatus::Paused {
                return Err(RpcError::unsupported("the task is not waiting for input").into());
            }
            let answers = a2a::answers(&msg.content, &current.pending)?;
            let ticket = st.supervisor.reserve(&served.name).map_err(|r| admission_fail(st, r))?;
            let inv = st.supervisor.resume(served.clone(), run_id, answers, ticket).await.map_err(|e| match e {
                ResumeError::Busy => Fail::from(RpcError::unsupported("the task is running")),
                ResumeError::Failed(e) => engine_fail(&e),
            })?;
            (inv, ctx)
        }
    };
    if streaming {
        return Ok(stream(st, id.clone(), inv, ctx, &served.name));
    }
    if msg.return_immediately {
        let queued = inv.entry.phase() == Phase::Queued;
        return Ok(rpc_ok(id, json!({"task": a2a::pending_task(inv.run_id(), &ctx, &served.name, queued, now_ms())})));
    }
    match inv.outcome().await {
        Ok(r) => Ok(rpc_ok(id, json!({"task": a2a::task(&r, &ctx, now_ms())}))),
        Err(e) => Err(engine_fail(&e)),
    }
}

struct Pump {
    id: Value,
    ctx: String,
    sub: Subscription,
    queue: VecDeque<Value>,
    finished: bool,
    done: bool,
}

fn stream(st: &AppState, id: Value, inv: Invocation, ctx: String, agent: &str) -> Response {
    let sub = st.supervisor.subscribe(&inv.entry, inv.first_seq.saturating_sub(1), Until::Generation(inv.generation));
    let first =
        json!({"task": a2a::pending_task(inv.run_id(), &ctx, agent, inv.entry.phase() == Phase::Queued, now_ms())});
    let pump = Pump { id, ctx, sub, queue: VecDeque::from([first]), finished: false, done: false };
    let events = futures::stream::unfold(pump, |mut s| async move {
        loop {
            if let Some(v) = s.queue.pop_front() {
                let msg = a2a::success(&s.id, v);
                return Some((Event::default().data(msg.to_string()), s));
            }
            if s.done {
                return None;
            }
            match s.sub.next().await {
                Some(b) => {
                    let out = a2a::stream_events(&b.envelope, &s.ctx, now_ms());
                    s.finished |= !out.is_empty();
                    s.queue.extend(out);
                }
                None => {
                    s.done = true;
                    if !s.finished {
                        let e = RpcError::internal(if s.sub.stopped() {
                            "the server is shutting down"
                        } else {
                            "the task ended without a result"
                        });
                        let msg = a2a::failure(&s.id, &e);
                        return Some((Event::default().data(msg.to_string()), s));
                    }
                }
            }
        }
    });
    sse(events, CancelGuard::none())
}

async fn get_task(st: &AppState, p: &Principal, served: &ServedAgent, id: &Value, params: &Value) -> RpcResult {
    let raw = a2a::task_id(params)?;
    let run_id = locate(st, p, served, &raw).await?;
    let ctx = context_of(st, run_id);
    if let Some(e) = st.supervisor.entry(run_id)
        && e.phase() == Phase::Queued
    {
        return Ok(rpc_ok(id, a2a::pending_task(run_id, &ctx, &served.name, true, now_ms())));
    }
    let r = st.supervisor.get(served, run_id).await.map_err(|e| engine_fail(&e))?;
    let r = r.ok_or_else(|| RpcError::task_not_found(&raw))?;
    Ok(rpc_ok(id, a2a::task(&r, &ctx, now_ms())))
}

async fn cancel_task(st: &AppState, p: &Principal, served: &ServedAgent, id: &Value, params: &Value) -> RpcResult {
    let raw = a2a::task_id(params)?;
    let run_id = locate(st, p, served, &raw).await?;
    let ctx = context_of(st, run_id);
    match st.supervisor.cancel(served, run_id).await.map_err(|e| engine_fail(&e))? {
        CancelOutcome::Cancelled(r) => Ok(rpc_ok(id, a2a::task(&r, &ctx, now_ms()))),
        CancelOutcome::AlreadyEnded(r) => Err(RpcError::not_cancelable(&raw, a2a::task_state(&r)).into()),
        CancelOutcome::NotFound => Err(RpcError::task_not_found(&raw).into()),
    }
}
