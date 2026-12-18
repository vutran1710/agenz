//! Shared harness for the integration tests: agent files in a tempdir, a tiny HTTP
//! tool server on 127.0.0.1:0, and helpers that drive `Server::router()` with
//! `tower::ServiceExt::oneshot`.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use agenz_server::{Server, ServerConfig, ServerError, build};
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tower::ServiceExt;

/// The API key every harness accepts for every agent.
pub const KEY: &str = "test-key";
/// A key limited to the `greet` agent.
pub const GREET_ONLY: &str = "greet-only";

/// No model, no tools: returns text.
pub const GREET: &str = r#"
name: greet
version: 1.2.0
description: Says hello
steps:
  hello:
    return: "hello {{ $input }}"
"#;

/// Returns its input and context, to check what a protocol passed in.
pub const ECHO: &str = r#"
name: echo
steps:
  echo:
    return: { text: $input, context: $context }
"#;

/// Pauses on an ask to `lead` (`pause`), with choices that carry fields. The ask's key
/// is `review`.
pub const APPROVE: &str = r#"
name: approve
types:
  Decision:
    one of:
      - approve
      - reject: { reason: text }
ask:
  lead: pause
steps:
  review:
    ask: lead
    question: "Approve {{ $input }}?"
    choices: Decision
    next:
      approve: approved
      reject: rejected
  approved:
    return: { status: approved }
  rejected:
    return: { status: "rejected: {{ $review.reject.reason }}" }
"#;

/// Asks `reviewer`, reached over HTTP (served by [`Tools`], which approves), so the run
/// never pauses. `TOOLS` in the text is replaced by the tool server's address.
pub const REVIEWED: &str = r#"
name: reviewed
types:
  Decision:
    one of:
      - approve
      - reject: { reason: text }
ask:
  reviewer:
    http: { url: "http://TOOLS/review", headers: { X-Token: t } }
steps:
  review:
    ask: reviewer
    question: "Approve {{ $input }}?"
    choices: Decision
  approved:
    return: { status: approved, decision: $review }
"#;

/// Asks `customer`, declared `{}`: in server mode questions to them pause the run
/// unless `provide.people` says otherwise.
pub const HAND_OFF: &str = r#"
name: hand-off
ask:
  customer: {}
steps:
  wrap:
    ask: customer
    question: "Gift wrap {{ $input }}?"
    choices: yes/no
"#;

/// Calls `ship_order`, declared `{}` and provided by the harness config over HTTP
/// (served by [`Tools`]); orders starting with `hold` block until [`Tools::release`].
pub const SHIP: &str = r#"
name: ship
tools:
  ship_order: {}
steps:
  receipt:
    tool: ship_order
    with: { order: $input }
"#;

/// Runs the handler `find_order`, which `provide.handlers` maps to [`Tools`]'s
/// `/handler` (it returns `{got: <what it was sent>}`).
pub const LOOKUP: &str = r#"
name: lookup
steps:
  find:
    run: find_order
    with: { order: $input }
"#;

/// Needs a tool the server config does not provide.
pub const NEEDS_TOOL: &str = r#"
name: needs-tool
tools:
  missing_tool: {}
steps:
  call:
    tool: missing_tool
    with: { q: $input }
"#;

pub fn agent_src(name: &str) -> &'static str {
    match name {
        "greet" => GREET,
        "echo" => ECHO,
        "approve" => APPROVE,
        "reviewed" => REVIEWED,
        "hand-off" => HAND_OFF,
        "ship" => SHIP,
        "lookup" => LOOKUP,
        "needs-tool" => NEEDS_TOOL,
        other => panic!("no test agent `{other}`"),
    }
}

/// The in-test tool server.
#[derive(Clone)]
pub struct Tools {
    pub addr: SocketAddr,
    gate: Arc<Semaphore>,
    /// Questions posted to `/review` (the `reviewer` of [`REVIEWED`]).
    pub asked: Arc<Mutex<Vec<Value>>>,
}

impl Tools {
    pub async fn start() -> Tools {
        let gate = Arc::new(Semaphore::new(0));
        let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
        let g = gate.clone();
        let h = asked.clone();
        let app = Router::new()
            .route(
                "/ship",
                post(move |axum::Json(v): axum::Json<Value>| {
                    let g = g.clone();
                    async move {
                        let order = v["order"].as_str().unwrap_or_default().to_string();
                        if order.starts_with("hold") {
                            g.acquire().await.unwrap().forget();
                        }
                        axum::Json(json!({ "id": format!("r-{order}") }))
                    }
                }),
            )
            .route("/handler", post(|axum::Json(v): axum::Json<Value>| async move { axum::Json(json!({ "got": v })) }))
            .route(
                "/review",
                post(move |axum::Json(v): axum::Json<Value>| {
                    let h = h.clone();
                    async move {
                        h.lock().unwrap().push(v);
                        axum::Json(json!({ "answer": "approve" }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Tools { addr, gate, asked }
    }

    /// Let `n` held tool calls finish.
    pub fn release(&self, n: usize) {
        self.gate.add_permits(n);
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

/// A built server plus everything it was built from.
pub struct Harness {
    pub server: Server,
    pub router: Router,
    pub tools: Tools,
    pub dir: TempDir,
}

/// Write one agent file, `<dir>/agents/<name>.agent.yaml`.
pub fn write_agent(dir: &TempDir, name: &str, src: &str, tools: &Tools) {
    let adir = dir.path().join("agents");
    std::fs::create_dir_all(&adir).unwrap();
    std::fs::write(adir.join(format!("{name}.agent.yaml")), src.replace("TOOLS", &tools.addr.to_string())).unwrap();
}

/// Write the agents and a config into a tempdir and return the config file path. The
/// config accepts [`KEY`] and [`GREET_ONLY`] and provides `ship_order`, unless `extra`
/// has its own `auth:` or `provide:`.
pub fn write_config(dir: &TempDir, agents: &[&str], tools: &Tools, extra: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir.path().join("agents")).unwrap();
    for a in agents {
        write_agent(dir, a, agent_src(a), tools);
    }
    let auth = if extra.contains("auth:") {
        String::new()
    } else {
        format!("auth:\n  api_keys:\n    - {KEY}\n    - {{ key: {GREET_ONLY}, agents: [greet] }}\n")
    };
    let provide = if extra.contains("provide:") {
        String::new()
    } else {
        format!("provide:\n  tools:\n    ship_order:\n      http: {{ url: \"{}\" }}\n", tools.url("/ship"))
    };
    let cfg = format!("listen: 127.0.0.1:0\nagents: [\"agents/*.agent.yaml\"]\n{auth}{provide}{extra}");
    let path = dir.path().join("server.agenz.yaml");
    std::fs::write(&path, cfg).unwrap();
    path
}

pub async fn try_harness(agents: &[&str], extra: &str) -> Result<Harness, ServerError> {
    try_harness_with(Tools::start().await, agents, extra).await
}

/// [`try_harness`] with a tool server already started (for configs that name it).
pub async fn try_harness_with(tools: Tools, agents: &[&str], extra: &str) -> Result<Harness, ServerError> {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, agents, &tools, extra);
    let server = build(ServerConfig::from_file(&path)?).await?;
    let router = server.router();
    Ok(Harness { server, router, tools, dir })
}

pub async fn harness(agents: &[&str], extra: &str) -> Harness {
    try_harness(agents, extra).await.unwrap_or_else(|e| panic!("server did not build: {e}"))
}

pub async fn harness_with(tools: Tools, agents: &[&str], extra: &str) -> Harness {
    try_harness_with(tools, agents, extra).await.unwrap_or_else(|e| panic!("server did not build: {e}"))
}

/// A response with its body read.
#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text()))
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn sse(&self) -> Vec<Sse> {
        parse_sse(&self.text())
    }

    /// Assert an RFC 9457 problem with this status and type slug.
    pub fn assert_problem(&self, status: u16, slug: &str) -> Value {
        assert_eq!(self.status.as_u16(), status, "{}", self.text());
        assert_eq!(self.header("content-type"), Some("application/problem+json"));
        let p = self.json();
        assert_eq!(p["type"], format!("urn:agenz:problem:{slug}"), "{p}");
        assert_eq!(p["status"], status);
        assert!(p["title"].is_string() && p["detail"].is_string());
        p
    }
}

/// One SSE message.
#[derive(Clone, Debug)]
pub struct Sse {
    pub id: Option<String>,
    pub event: Option<String>,
    pub data: Value,
}

pub fn parse_sse(text: &str) -> Vec<Sse> {
    text.split("\n\n")
        .filter_map(|block| {
            let mut m = Sse { id: None, event: None, data: Value::Null };
            let mut data = String::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("id:") {
                    m.id = Some(v.trim().to_string());
                } else if let Some(v) = line.strip_prefix("event:") {
                    m.event = Some(v.trim().to_string());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.strip_prefix(' ').unwrap_or(v));
                }
            }
            if data.is_empty() {
                return None;
            }
            m.data = serde_json::from_str(&data).unwrap_or(Value::String(data));
            Some(m)
        })
        .collect()
}

pub fn request(method: &str, uri: &str, key: Option<&str>, body: Option<&Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header("authorization", format!("Bearer {k}"));
    }
    if body.is_some() {
        b = b.header("content-type", "application/json");
    }
    if uri.starts_with("/a2a/") {
        b = b.header("a2a-version", "1.0");
    }
    b.body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty)).unwrap()
}

pub async fn send(router: &Router, req: Request<Body>) -> Resp {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    Resp { status, headers, body }
}

impl Harness {
    pub async fn call(&self, method: &str, uri: &str, key: Option<&str>, body: Option<Value>) -> Resp {
        send(&self.router, request(method, uri, key, body.as_ref())).await
    }

    pub async fn get(&self, uri: &str) -> Resp {
        self.call("GET", uri, Some(KEY), None).await
    }

    pub async fn post(&self, uri: &str, body: Value) -> Resp {
        self.call("POST", uri, Some(KEY), Some(body)).await
    }

    /// Start a run of `input` text and return its result (sync mode).
    pub async fn run(&self, agent: &str, input: &str) -> Value {
        let r = self.post(&format!("/v1/agents/{agent}/runs"), json!({ "input": input })).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r.json()
    }

    /// Start a run with `?async=true` and return its id.
    pub async fn start_async(&self, agent: &str, input: &str) -> String {
        let r = self.post(&format!("/v1/agents/{agent}/runs?async=true"), json!({ "input": input })).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
        r.json()["run_id"].as_str().unwrap().to_string()
    }

    /// Wait until a run reaches `status` (polling).
    pub async fn wait_status(&self, run_id: &str, status: &str) -> Value {
        for _ in 0..200 {
            let r = self.get(&format!("/v1/runs/{run_id}")).await;
            if r.status == StatusCode::OK && r.json()["status"] == status {
                return r.json();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("run {run_id} never reached {status}: {}", self.get(&format!("/v1/runs/{run_id}")).await.text());
    }

    /// A JSON-RPC call to the A2A endpoint of `agent`.
    pub async fn a2a(&self, agent: &str, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        let r = self.post(&format!("/a2a/{agent}"), body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let v = r.json();
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 7);
        v
    }
}

/// Event types of a native SSE stream.
pub fn kinds(events: &[Sse]) -> Vec<String> {
    events.iter().map(|e| e.event.clone().unwrap_or_default()).collect()
}

/// `type` fields of an AG-UI stream.
pub fn agui_types(events: &[Sse]) -> Vec<String> {
    events.iter().map(|e| e.data["type"].as_str().unwrap_or_default().to_string()).collect()
}
