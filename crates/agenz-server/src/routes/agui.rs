//! `POST /agui/{agent}`: AG-UI run input in, AG-UI events out over SSE.
//!
//! Errors before the run starts (bad input, unknown run, invalid answers, 429) are HTTP
//! problems with no stream, per the AG-UI HTTP binding. A client disconnect cancels the
//! run unless `?detach=true`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, Path, Query, State};
use axum::response::sse::Event;
use axum::routing::post;
use serde_json::Value;

use super::{AppState, CancelGuard, HandlerResult, flag, invocation_problem, read_json, resume_problem, sse};
use crate::auth::Principal;
use crate::protocols::agui::{self, Mapper, Request};
use crate::protocols::problem::Problem;
use crate::runs::{CancelOutcome, Invocation, Subscription, Until};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/agui/{agent}", post(run))
}

async fn run(
    State(st): State<Arc<AppState>>,
    Extension(p): Extension<Principal>,
    Path(agent): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Result<Bytes, BytesRejection>,
) -> HandlerResult {
    let served = st.served(&p, &agent)?;
    let body = read_json(body, st.settings.max_body)?;
    let input = agui::parse_input(&body, served.text_input.as_deref()).map_err(Problem::bad_request)?;
    let mut mapper = Mapper::new(&input.thread_id, &input.run_id);
    let detach = flag(&q, "detach");
    match input.request {
        Request::Start { input } => {
            let input = served.agent.engine().validate_input(input).map_err(|e| Problem::from_engine(&e))?;
            let ticket = st.supervisor.reserve(&served.name).map_err(|r| st.rejected(r))?;
            let inv = st.supervisor.start(served, input, ticket, None);
            Ok(stream(&st, inv, mapper, detach))
        }
        Request::Resume { run_id, answers } => {
            let (run_id, owner) = st.locate_run(&p, &run_id.to_string()).await?;
            if owner.name != served.name {
                return Err(Problem::unknown_run(&run_id.to_string()).into());
            }
            let ticket = st.supervisor.reserve(&served.name).map_err(|r| st.rejected(r))?;
            let inv = st.supervisor.resume(served, run_id, answers, ticket).await.map_err(|e| resume_problem(&e))?;
            Ok(stream(&st, inv, mapper, detach))
        }
        Request::Cancel { run_id } => {
            let (run_id, owner) = st.locate_run(&p, &run_id.to_string()).await?;
            if owner.name != served.name {
                return Err(Problem::unknown_run(&run_id.to_string()).into());
            }
            let r = match st.supervisor.cancel(&served, run_id).await.map_err(|e| invocation_problem(&e))? {
                CancelOutcome::Cancelled(r) | CancelOutcome::AlreadyEnded(r) => r,
                CancelOutcome::NotFound => return Err(Problem::unknown_run(&run_id.to_string()).into()),
            };
            let events: Vec<Event> = mapper.finish(&r).into_iter().map(data_event).collect();
            Ok(sse(futures::stream::iter(events), CancelGuard::none()))
        }
    }
}

fn data_event(v: Value) -> Event {
    Event::default().data(v.to_string())
}

struct Pump {
    sub: Subscription,
    mapper: Mapper,
    inv: Invocation,
    queue: VecDeque<Value>,
    done: bool,
}

fn stream(st: &AppState, inv: Invocation, mapper: Mapper, detach: bool) -> axum::response::Response {
    let guard = CancelGuard::new(&inv.cancel, !detach);
    let sub = st.supervisor.subscribe(&inv.entry, inv.first_seq.saturating_sub(1), Until::Generation(inv.generation));
    let pump = Pump { sub, mapper, inv, queue: VecDeque::new(), done: false };
    let events = futures::stream::unfold(pump, |mut s| async move {
        loop {
            if let Some(v) = s.queue.pop_front() {
                return Some((data_event(v), s));
            }
            if s.done {
                return None;
            }
            match s.sub.next().await {
                Some(b) => {
                    let mapped = s.mapper.map(&b.envelope);
                    s.queue.extend(mapped);
                }
                None => {
                    s.done = true;
                    if !s.mapper.is_finished() {
                        let (msg, code) = if s.sub.stopped() {
                            ("the server is shutting down".to_string(), "shutdown")
                        } else {
                            match s.inv.entry.wait_generation(s.inv.generation, Some(Duration::from_secs(1))).await {
                                Some(Err(e)) => (e.to_string(), "internal"),
                                _ => ("the run ended without a result".to_string(), "internal"),
                            }
                        };
                        let tail = s.mapper.error(&msg, code);
                        s.queue.extend(tail);
                    }
                }
            }
        }
    });
    sse(events, guard)
}
