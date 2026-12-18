//! Local servers, MCP mocks and builders shared by the tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{AskId, AskKind, AskRequest, Dur, Pick, RunId, StepId, ToolDecl, ToolRunner, Value, json};
use agenz_ports::{Cx, TraceContext};
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;

pub const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

pub async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A context at step `lookup`, with tracing on.
pub fn cx() -> Cx {
    let mut cx = Cx::new(RunId::new(), StepId::new("lookup"));
    cx.trace = TraceContext { trace_id: "0af7651916cd43dd8448eb211c80319c".into(), span_id: "b7ad6b7169203331".into() };
    cx
}

pub fn header(h: &HeaderMap, name: &str) -> Value {
    h.get(name).and_then(|v| v.to_str().ok()).map_or(Value::Null, |s| json!(s))
}

pub fn sse(events: &[Value]) -> Response {
    let mut body = String::from(": stream opened\n\n");
    for e in events {
        body.push_str(&format!("event: message\ndata: {e}\n\n"));
    }
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

pub fn json_response(status: StatusCode, v: Value) -> Response {
    (status, Json(v)).into_response()
}

pub fn ask(to: &str, run_id: RunId) -> AskRequest {
    AskRequest {
        ask_id: AskId::new("decide"),
        key: "decide".into(),
        run_id,
        step: StepId::new("decide"),
        item: None,
        to: to.into(),
        kind: AskKind::Ask,
        question: "Refund 40 USD for order A-1?".into(),
        choices: vec![],
        pick: Pick::One,
        min: 0,
        max: None,
        allow_other: true,
        answer_schema: json!({ "type": "string" }),
        deadline_ms: None,
    }
}

/// A tool declared with `runner` and the resolved `config`.
pub fn tool(name: &str, runner: ToolRunner, config: Value) -> ToolDecl {
    ToolDecl {
        name: name.into(),
        description: None,
        input: None,
        runner,
        config_src: config.clone(),
        config,
        timeout: None,
        retries: 0,
        confirm: None,
    }
}

pub fn with_policy(mut t: ToolDecl, timeout: Option<Duration>, retries: u32) -> ToolDecl {
    t.timeout = timeout.map(Dur::from);
    t.retries = retries;
    t
}

/// A fresh, empty folder for one test.
pub fn temp_dir(name: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write an executable file.
#[cfg(unix)]
pub fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// ----- MCP over HTTP: modern (2026-07-28) -----------------------------------------------

#[derive(Default)]
pub struct McpLog {
    pub methods: Vec<String>,
    pub headers: Vec<HeaderMap>,
    pub bodies: Vec<Value>,
}

pub type Log = Arc<Mutex<McpLog>>;

pub fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A 2026-07-28 server: no initialize, everything in `_meta` and headers.
async fn modern_mcp(State(log): State<Log>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let method = msg["method"].as_str().unwrap_or("").to_string();
    {
        let mut l = log.lock().unwrap();
        l.methods.push(method.clone());
        l.headers.push(headers.clone());
        l.bodies.push(msg.clone());
    }
    let id = msg["id"].clone();
    let version = header(&headers, "mcp-protocol-version");
    if version != json!("2026-07-28") {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32022, "message": "Unsupported protocol version",
                    "data": { "supported": ["2026-07-28"], "requested": version } } }),
        );
    }
    if msg["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != json!("2026-07-28")
        || header(&headers, "mcp-method") != json!(method)
    {
        return json_response(StatusCode::BAD_REQUEST, rpc_error(id, -32020, "Header mismatch"));
    }
    match method.as_str() {
        "tools/list" => json_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "resultType": "complete", "ttlMs": 60000, "cacheScope": "public",
                "tools": [
                    { "name": "search", "inputSchema": { "type": "object", "properties": { "query": { "type": "string" } } } },
                    { "name": "regional", "inputSchema": { "type": "object", "properties": {
                        "region": { "type": "string", "x-mcp-header": "Region" }, "q": { "type": "string" } } } }
                ] } }),
        ),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            if header(&headers, "mcp-name") != json!(name) {
                return json_response(StatusCode::BAD_REQUEST, rpc_error(id, -32020, "Mcp-Name mismatch"));
            }
            let args = msg["params"]["arguments"].clone();
            match name {
                "search" => json_response(
                    StatusCode::OK,
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "resultType": "complete",
                        "content": [{ "type": "text", "text": "{\"hits\":1}" }],
                        "structuredContent": { "hits": 1, "query": args["query"] }, "isError": false } }),
                ),
                "notes" => sse(&[
                    json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": { "progress": 1, "total": 2 } }),
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "resultType": "complete",
                        "content": [{ "type": "text", "text": "{\"notes\":[\"a\",\"b\"]}" }] } }),
                ]),
                "regional" => {
                    if header(&headers, "mcp-param-region") != args["region"] {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            rpc_error(id, -32020, "Mcp-Param-Region mismatch"),
                        );
                    }
                    json_response(
                        StatusCode::OK,
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "eu result" }] } }),
                    )
                }
                "fails" => json_response(
                    StatusCode::OK,
                    json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "rate limit exceeded" }], "isError": true } }),
                ),
                "strict" => json_response(StatusCode::BAD_REQUEST, rpc_error(id, -32602, "Invalid params: missing q")),
                _ => json_response(StatusCode::OK, rpc_error(id, -32602, &format!("Unknown tool: {name}"))),
            }
        }
        _ => json_response(StatusCode::NOT_FOUND, rpc_error(id, -32601, "Method not found")),
    }
}

pub fn modern_app(log: Log) -> Router {
    Router::new().route("/mcp", post(modern_mcp)).with_state(log)
}

/// A server that only speaks legacy versions (2025-06-18): it answers the modern probe
/// with -32022.
async fn version_fallback_mcp(State(log): State<Log>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let method = msg["method"].as_str().unwrap_or("").to_string();
    log.lock().unwrap().methods.push(method.clone());
    let id = msg["id"].clone();
    match method.as_str() {
        "initialize" => json_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": { "name": "s", "version": "1" } } }),
        ),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/call" if header(&headers, "mcp-protocol-version") == json!("2025-06-18") => json_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "plain words" }] } }),
        ),
        _ => json_response(
            StatusCode::BAD_REQUEST,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32022, "message": "Unsupported protocol version",
                    "data": { "supported": ["2025-06-18"], "requested": "2026-07-28" } } }),
        ),
    }
}

pub fn version_fallback_app(log: Log) -> Router {
    Router::new().route("/mcp", post(version_fallback_mcp)).with_state(log)
}

// ----- MCP over HTTP: legacy (2025-11-25) -----------------------------------------------

#[derive(Default)]
pub struct LegacyState {
    pub log: Vec<String>,
    pub sessions: Vec<String>,
    pub initializes: usize,
    pub expire_next: bool,
}

pub type Legacy = Arc<Mutex<LegacyState>>;

/// A 2025-11-25 server: initialize → session id → tools/call answered over SSE, with a
/// server-to-client ping on the stream.
async fn legacy_mcp(State(st): State<Legacy>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    if msg["params"]["name"] == json!("slow")
        && msg["method"] == json!("tools/call")
        && headers.contains_key("mcp-session-id")
    {
        st.lock().unwrap().log.push("tools/call".into());
        tokio::time::sleep(Duration::from_secs(10)).await;
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    legacy_mcp_sync(&st, &headers, &msg)
}

fn legacy_mcp_sync(st: &Legacy, headers: &HeaderMap, msg: &Value) -> Response {
    let method = msg["method"].as_str().unwrap_or("").to_string();
    let id = msg["id"].clone();
    let session = header(headers, "mcp-session-id");
    let mut s = st.lock().unwrap();
    if method.is_empty() {
        // A client response (to our ping).
        s.log.push(format!("response:{}", msg["id"]));
        return StatusCode::ACCEPTED.into_response();
    }
    s.log.push(method.clone());
    if method == "initialize" {
        if msg["params"]["protocolVersion"] != json!("2025-11-25") {
            return json_response(StatusCode::OK, rpc_error(id, -32602, "Unsupported protocol version"));
        }
        s.initializes += 1;
        let sid = format!("sess-{}", s.initializes);
        s.sessions.push(sid.clone());
        let mut r = json_response(
            StatusCode::OK,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-11-25",
                "capabilities": { "tools": {} }, "serverInfo": { "name": "legacy", "version": "0.1" } } }),
        );
        r.headers_mut().insert("mcp-session-id", sid.parse().unwrap());
        return r;
    }
    let Some(sid) = session.as_str() else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32000, "message": "Bad Request: No valid session ID provided" } }),
        );
    };
    if s.sessions.last().map(String::as_str) != Some(sid) {
        return (StatusCode::NOT_FOUND, "session not found").into_response();
    }
    if header(headers, "mcp-protocol-version") != json!("2025-11-25") {
        return (StatusCode::BAD_REQUEST, "bad protocol version").into_response();
    }
    match method.as_str() {
        "notifications/initialized" | "notifications/cancelled" => StatusCode::ACCEPTED.into_response(),
        "tools/call" => {
            if s.expire_next {
                s.expire_next = false;
                s.sessions.clear();
                return (StatusCode::NOT_FOUND, "session expired").into_response();
            }
            let args = msg["params"]["arguments"].clone();
            sse(&[
                json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": { "level": "info", "data": "working" } }),
                json!({ "jsonrpc": "2.0", "id": "srv-ping-1", "method": "ping" }),
                json!({ "jsonrpc": "2.0", "id": id, "result": {
                    "content": [{ "type": "text", "text": format!("{{\"echo\": {args}}}") }] } }),
            ])
        }
        _ => json_response(StatusCode::OK, rpc_error(id, -32601, "Method not found")),
    }
}

pub fn legacy_app(st: Legacy) -> Router {
    Router::new().route("/mcp", post(legacy_mcp)).with_state(st)
}
