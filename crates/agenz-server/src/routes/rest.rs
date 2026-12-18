//! Native REST routes (`/v1/...`).

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::response::sse::Event;
use axum::routing::{get, post};
use futures::StreamExt;
use serde_json::{Value, json};

use super::{AppState, CancelGuard, HandlerResult, flag, invocation_problem, json, read_json, resume_problem, sse};
use crate::auth::Principal;
use crate::protocols::problem::Problem;
use crate::protocols::rest;
use crate::runs::{CancelOutcome, Invocation, Subscription, Until};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/agents", get(list_agents))
        .route("/v1/agents/{agent}", get(describe_agent))
        .route("/v1/agents/{agent}/runs", post(start_run))
        .route("/v1/runs/{run_id}", get(get_run))
        .route("/v1/runs/{run_id}/events", get(run_events))
        .route("/v1/runs/{run_id}/resume", post(resume_run))
        .route("/v1/runs/{run_id}/cancel", post(cancel_run))
}

type Q = Query<HashMap<String, String>>;

async fn list_agents(State(st): State<Arc<AppState>>, Extension(p): Extension<Principal>) -> Response {
    let agents: Vec<Value> =
        st.registry.iter().filter(|a| p.allows(&a.name)).map(|a| rest::agent_summary(a.program())).collect();
    json(StatusCode::OK, &json!({ "agents": agents }))
}

async fn describe_agent(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(agent): Path<String>,
) -> HandlerResult {
    let a = st.served(&p, &agent)?;
    Ok(json(StatusCode::OK, &rest::agent_description(a.program())))
}

async fn start_run(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(agent): Path<String>,
    Query(q): Q,
    body: Result<Bytes, BytesRejection>,
) -> HandlerResult {
    let served = st.served(&p, &agent)?;
    let body = read_json(body, st.settings.max_body)?;
    let (input, context) = rest::parse_start(body).map_err(|e| match e {
        rest::BodyError::Malformed(m) => Problem::bad_request(m),
        rest::BodyError::InvalidInput(m) => Problem::invalid_input(m),
    })?;
    let input = st.run_input(&p, input, context);
    let ticket = st.supervisor.reserve(&served.name).map_err(|r| st.rejected(r))?;
    let inv = st.supervisor.start(served, input, ticket, None);
    respond(&st, inv, &q).await
}

async fn resume_run(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(run_id): Path<String>,
    Query(q): Q,
    body: Result<Bytes, BytesRejection>,
) -> HandlerResult {
    let (run_id, served) = st.locate_run(&p, &run_id).await?;
    let answers = rest::parse_resume(read_json(body, st.settings.max_body)?).map_err(Problem::bad_request)?;
    let ticket = st.supervisor.reserve(&served.name).map_err(|r| st.rejected(r))?;
    let inv = st.supervisor.resume(served, run_id, answers, ticket).await.map_err(|e| resume_problem(&e))?;
    respond(&st, inv, &q).await
}

/// Answer for a started invocation: `202` (`?async`), SSE (`?stream`) or the result.
async fn respond(st: &AppState, inv: Invocation, q: &HashMap<String, String>) -> HandlerResult {
    if flag(q, "async") {
        let mut resp = json(StatusCode::ACCEPTED, &rest::accepted(inv.run_id()));
        if let Ok(v) = HeaderValue::from_str(&format!("/v1/runs/{}", inv.run_id())) {
            resp.headers_mut().insert(header::LOCATION, v);
        }
        return Ok(resp);
    }
    let guard = CancelGuard::new(&inv.cancel, !flag(q, "detach"));
    if flag(q, "stream") {
        let sub =
            st.supervisor.subscribe(&inv.entry, inv.first_seq.saturating_sub(1), Until::Generation(inv.generation));
        return Ok(sse_events(sub, guard));
    }
    let out = inv.outcome().await;
    guard.disarm();
    match out {
        Ok(r) => Ok(json(StatusCode::OK, &json!(r))),
        Err(e) => Err(invocation_problem(&e).into()),
    }
}

/// Native SSE: `id` = per-run sequence number, `event` = type, `data` = event JSON.
fn sse_events(sub: Subscription, guard: CancelGuard) -> Response {
    let events = sub.into_stream().map(|b| {
        let (id, kind, data) = rest::sse_fields(&b.envelope, &b.json);
        Event::default().id(id).event(kind).data(data)
    });
    sse(events, guard)
}

async fn get_run(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(raw): Path<String>,
    Query(q): Q,
) -> HandlerResult {
    let wait = q
        .get("wait")
        .map(|w| rest::parse_wait(w, st.settings.max_wait.max(std::time::Duration::from_millis(1))))
        .transpose()
        .map_err(Problem::bad_request)?;
    let (run_id, served) = st.locate_run(&p, &raw).await?;
    let r = match wait {
        Some(d) => st.supervisor.wait(&served, run_id, d).await,
        None => st.supervisor.get(&served, run_id).await,
    }
    .map_err(|e| invocation_problem(&e))?;
    match r {
        Some(r) => Ok(json(StatusCode::OK, &json!(r))),
        None => Err(Problem::unknown_run(&raw).into()),
    }
}

async fn run_events(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(raw): Path<String>,
    Query(q): Q,
    headers: HeaderMap,
) -> HandlerResult {
    let (run_id, served) = st.locate_run(&p, &raw).await?;
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| q.get("after").cloned())
        .map(|s| s.trim().parse::<u64>().map_err(|_| Problem::bad_request(format!("`{s}` is not an event id"))))
        .transpose()?
        .unwrap_or(0);
    let until = if flag(&q, "follow") { Until::Terminal } else { Until::Idle };
    let entry = match st.supervisor.entry(run_id) {
        Some(e) => e,
        None => {
            // No buffered events (e.g. after a restart): replay the stored outcome as a
            // single `run_ended`, when there is one.
            let stored = st.supervisor.get(&served, run_id).await.map_err(|e| invocation_problem(&e))?;
            match stored {
                Some(r) if r.status != agenz::RunStatus::Running => st.supervisor.adopt(&served.name, r),
                _ => {
                    return Err(Problem::new(
                        404,
                        "events-not-retained",
                        "The run's events are not available here",
                        format!("run {run_id} is not running in this server and has no stored outcome"),
                    )
                    .into());
                }
            }
        }
    };
    Ok(sse_events(st.supervisor.subscribe(&entry, after, until), CancelGuard::none()))
}

async fn cancel_run(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(raw): Path<String>,
) -> HandlerResult {
    let (run_id, served) = st.locate_run(&p, &raw).await?;
    match st.supervisor.cancel(&served, run_id).await.map_err(|e| invocation_problem(&e))? {
        CancelOutcome::Cancelled(r) => Ok(json(StatusCode::OK, &json!(r))),
        CancelOutcome::AlreadyEnded(r) => Err(Problem::conflict(
            "run-ended",
            "The run has already ended",
            format!("run {run_id} is {} and cannot be cancelled", r.status.as_str()),
        )
        .with("result", json!(r))
        .into()),
        CancelOutcome::NotFound => Err(Problem::unknown_run(&raw).into()),
    }
}
