//! Agenz embedded in an axum app.
//!
//! One `Agent` per process, built at startup and shared by every handler; the host
//! callbacks (two tools and a `custom` model gateway) are plain async closures. Runs
//! are checkpointed to sqlite, so any number of these processes can share them: a run
//! started by one is read, resumed or collected by another, and a pause is resumed by
//! exactly one of them (D-52).
//!
//! Configuration (environment): `ADDR` (default `127.0.0.1:3000`; port 0 picks a free
//! one), `RUNS_DB` (default `runs.db`), `AGENT_FILE` (default: the shared example agent).
//! The first line on stdout is `listening on http://<addr>`.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agenz::model::{ChatRequest, ChatResponse, Finish, HostError, Message, RunInput};
use agenz::{Agent, AgentError, Checkpoints, EngineError, RunId};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;

#[derive(Clone)]
struct App {
    agent: Agent,
    pid: u32,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::var("ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let db = PathBuf::from(std::env::var("RUNS_DB").unwrap_or_else(|_| "runs.db".into()));
    let agent_file = std::env::var("AGENT_FILE")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../agents/refund-desk.agent.yaml").into());

    let app = App { agent: build_agent(Path::new(&agent_file), &db)?, pid: std::process::id() };
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router(app)).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

fn router(app: App) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/runs", post(start))
        .route("/runs/stream", post(start_streaming))
        .route("/runs/{id}", get(read))
        .route("/runs/{id}/resume", post(resume))
        .route("/jobs", post(start_in_background))
        .with_state(app)
}

/// The agent and the app's callbacks. Deterministic: no network, no API key.
fn build_agent(agent_file: &Path, db: &Path) -> Result<Agent, AgentError> {
    let refunds = db.with_file_name("refunds.log");
    let pid = std::process::id();
    Agent::from_file(agent_file)
        // Every process opens the same file; sqlite (WAL) arbitrates.
        .checkpoints(Checkpoints::Uri(format!("sqlite://{}", db.display())))
        .tool("lookup_order", |input, _cx| async move {
            let id = input["order_id"].as_str().unwrap_or_default();
            match id.split_once('-').map(|(prefix, _)| prefix) {
                Some("A") => Ok(json!({ "status": "paid", "amount": 40 })),
                Some("B") => Ok(json!({ "status": "shipped", "amount": 99 })),
                _ => Err(HostError::Failed { message: format!("no order `{id}`") }),
            }
        })
        .tool("issue_refund", move |input, cx| {
            let refunds = refunds.clone();
            async move {
                // The side effect: one line per refund, appended by whichever process ran it.
                let line = format!("{} {} {}\n", cx.run_id, input["order_id"].as_str().unwrap_or_default(), pid);
                let mut f = tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&refunds)
                    .await
                    .map_err(|e| HostError::Failed { message: e.to_string() })?;
                f.write_all(line.as_bytes()).await.map_err(|e| HostError::Failed { message: e.to_string() })?;
                Ok(json!({ "refund_id": format!("R-{}", cx.run_id) }))
            }
        })
        .llm("demo_model", |req: ChatRequest, _cx| async move {
            let prompt = req.messages.last().map(Message::joined_text).unwrap_or_default();
            let reply = if prompt.contains("charged twice") {
                "Sorry about the double charge. We are looking into a refund."
            } else {
                "Thanks for reaching out. We are reviewing your request."
            };
            Ok(ChatResponse {
                message: Message::assistant(reply),
                usage: None,
                finish: Finish::Stop,
                model: Some(req.model),
            })
        })
        .build()
}

async fn health(State(app): State<App>) -> Json<Value> {
    Json(json!({ "pid": app.pid }))
}

#[derive(Deserialize)]
struct Start {
    order_id: String,
    message: String,
}

impl Start {
    /// The customer's message is the run's text; the order id is a fact the app knows.
    fn input(self) -> RunInput {
        let context = Map::from_iter([("order_id".to_string(), Value::String(self.order_id))]);
        RunInput::new(self.message).with_context(context)
    }
}

/// Run until the run pauses at the approval ask (or ends).
async fn start(State(app): State<App>, Json(body): Json<Start>) -> Result<Json<Value>, ApiError> {
    let result = app.agent.run(body.input()).await?;
    Ok(Json(json!({ "pid": app.pid, "result": result })))
}

/// The same, as server-sent events; the stream ends when the run pauses or ends.
async fn start_streaming(
    State(app): State<App>,
    Json(body): Json<Start>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let run = app.agent.stream(body.input());
    let events = run.map(|e| {
        let data = serde_json::to_string(&e).unwrap_or_default();
        Ok(SseEvent::default().event(e.event.type_name()).id(e.seq.to_string()).data(data))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// Start a run on the runtime and return at once; collect it with `GET /runs/{id}?wait=`,
/// from this process or any other.
async fn start_in_background(
    State(app): State<App>,
    Json(body): Json<Start>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let run = app.agent.stream(body.input());
    let run_id = run.run_id();
    tokio::spawn(run.result());
    Ok((StatusCode::ACCEPTED, Json(json!({ "pid": app.pid, "run_id": run_id }))))
}

#[derive(Deserialize)]
struct Read {
    /// Seconds to wait for the run to pause or end.
    wait: Option<f64>,
}

async fn read(
    State(app): State<App>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<Read>,
) -> Result<Json<Value>, ApiError> {
    let run_id = parse_id(&id)?;
    let result = match q.wait {
        Some(s) => app.agent.wait(run_id, Duration::from_secs_f64(s.clamp(0.0, 60.0))).await?,
        None => app.agent.get(run_id).await?,
    };
    let result = result.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("unknown run {run_id}")))?;
    Ok(Json(json!({ "pid": app.pid, "result": result })))
}

#[derive(Deserialize)]
struct Resume {
    answers: Map<String, Value>,
}

async fn resume(
    State(app): State<App>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<Resume>,
) -> Result<Json<Value>, ApiError> {
    let result = app.agent.resume(parse_id(&id)?, body.answers).await?;
    Ok(Json(json!({ "pid": app.pid, "result": result })))
}

fn parse_id(id: &str) -> Result<RunId, ApiError> {
    id.parse().map_err(|e: String| ApiError(StatusCode::BAD_REQUEST, e))
}

struct ApiError(StatusCode, String);

impl From<AgentError> for ApiError {
    fn from(e: AgentError) -> Self {
        let status = match &e {
            AgentError::Engine(EngineError::InvalidAnswer { .. }) => StatusCode::BAD_REQUEST,
            AgentError::Engine(EngineError::UnknownRun(_)) => StatusCode::NOT_FOUND,
            // Not paused any more, or another process resumed it first.
            AgentError::Engine(
                EngineError::NotPaused { .. } | EngineError::IncompatibleCheckpoint(_) | EngineError::WrongAgent(..),
            ) => StatusCode::CONFLICT,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError(status, e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1, "pid": std::process::id() }))).into_response()
    }
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}
