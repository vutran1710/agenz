use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_model::program::SelectMode;
use agenz_model::{AskId, AskRequest, ChatRequest, GatewayError, HostError, RunId, StepId, Value, Write, json};
use agenz_ports::{Cx, Host, HumanReply, StateView, TraceContext};
use agenz_tools::{ConfigHost, ToolsConfig};
use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use rstest::rstest;

// ----- helpers -----------------------------------------------------------------------

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn cx() -> Cx {
    let mut cx = Cx::new(RunId::new(), StepId::new("lookup"));
    cx.trace = TraceContext { trace_id: "0af7651916cd43dd8448eb211c80319c".into(), span_id: "b7ad6b7169203331".into() };
    cx
}

fn host(cfg: Value) -> ConfigHost {
    let cfg: ToolsConfig = serde_json::from_value(cfg).expect("config deserializes");
    ConfigHost::new(cfg).expect("config is valid")
}

fn header(h: &HeaderMap, name: &str) -> Value {
    h.get(name).and_then(|v| v.to_str().ok()).map_or(Value::Null, |s| json!(s))
}

fn ask(hook: &str, run_id: RunId) -> AskRequest {
    AskRequest {
        ask_id: AskId::new("review.on.ask"),
        key: "review.on.ask".into(),
        run_id,
        step: StepId::new("review"),
        branch: None,
        hook: hook.into(),
        question: "Approve the refund?".into(),
        choices: vec![],
        select: SelectMode::One,
        min: 0,
        max: None,
        custom: true,
        answer_schema: json!({"type": "string"}),
        deadline_ms: None,
    }
}

fn sse(events: &[Value]) -> Response {
    let mut body = String::from(": stream opened\n\n");
    for e in events {
        body.push_str(&format!("event: message\ndata: {e}\n\n"));
    }
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn json_response(status: StatusCode, v: Value) -> Response {
    (status, Json(v)).into_response()
}

// ----- config ------------------------------------------------------------------------

#[test]
fn config_deserializes_from_server_yaml_shape() {
    // From text, so document order is kept (as it is from YAML).
    let cfg: ToolsConfig = serde_json::from_str(
        r#"{
        "tools": {
            "lookup_invoice": { "http": { "method": "POST", "url": "https://billing.internal/lookup", "timeout": "5s" } },
            "issue_refund": { "http": { "url": "https://billing.internal/refund", "headers": { "Authorization": "Bearer x" } } },
            "search_docs": { "mcp": { "server": "https://docs-mcp.internal/mcp", "tool": "search" } }
        },
        "handlers": { "load_customer": { "http": { "url": "https://crm.internal/agenz/load_customer" } } },
        "hooks": { "review_queue": { "webhook": { "url": "https://q.internal/asks", "timeout": "2s" } }, "quiet": "defer" },
        "default_hook": "defer"
    }"#,
    )
    .unwrap();
    assert_eq!(
        cfg.tools["lookup_invoice"],
        agenz_tools::ToolSource::Http(agenz_tools::HttpTarget {
            method: "POST".into(),
            url: "https://billing.internal/lookup".into(),
            headers: Default::default(),
            timeout: Some(agenz_model::Dur::from_secs(5)),
        })
    );
    assert_eq!(cfg.hooks["quiet"], agenz_tools::HookSource::Defer);
    assert_eq!(cfg.tools.len(), 3);
    let h = ConfigHost::new(cfg).unwrap();
    let reg = h.registry();
    assert_eq!(
        reg.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["lookup_invoice", "issue_refund", "search_docs"]
    );
    assert_eq!(reg.handlers, ["load_customer"]);
    assert_eq!(reg.hooks, ["defer", "review_queue", "quiet"]);
    assert!(reg.adapters.is_empty());

    // Typos in a target are rejected.
    let typo = serde_json::from_value::<ToolsConfig>(
        json!({ "tools": { "x": { "http": { "url": "http://a", "timout": "5s" } } } }),
    );
    assert!(typo.is_err());
}

/// One config with a problem in every section; the error names each.
#[rstest]
#[case::tool_url_not_a_url("tools.a")]
#[case::tool_method_unsupported("tools.b")]
#[case::mcp_server_not_http("tools.c")]
#[case::handler_using_get("handlers.h")]
#[case::redefined_defer_hook("hooks.defer")]
#[case::webhook_bad_header("hooks.w")]
#[case::unknown_default_hook("default_hook")]
fn invalid_config_reports_every_problem(#[case] part: &str) {
    let cfg: ToolsConfig = serde_json::from_value(json!({
        "tools": {
            "a": { "http": { "url": "not a url" } },
            "b": { "http": { "method": "TRACE", "url": "http://x" } },
            "c": { "mcp": { "server": "ftp://x", "tool": "t" } }
        },
        "handlers": { "h": { "http": { "method": "GET", "url": "http://x" } } },
        "hooks": { "defer": { "webhook": { "url": "http://x" } }, "w": { "webhook": { "url": "http://x", "headers": { "bad header": "v" } } } },
        "default_hook": "nope"
    }))
    .unwrap();
    let err = ConfigHost::new(cfg).unwrap_err();
    assert!(err.contains(part), "missing `{part}` in: {err}");
}

// ----- HTTP tools --------------------------------------------------------------------

async fn echo(headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    Json(json!({
        "body": body,
        "traceparent": header(&headers, "traceparent"),
        "run_id": header(&headers, "x-agenz-run-id"),
        "step": header(&headers, "x-agenz-step"),
        "auth": header(&headers, "authorization"),
        "content_type": header(&headers, "content-type"),
    }))
}

async fn query_echo(headers: HeaderMap, Query(pairs): Query<Vec<(String, String)>>) -> Json<Value> {
    let mut pairs = pairs;
    pairs.sort();
    Json(json!({ "pairs": pairs, "step": header(&headers, "x-agenz-step") }))
}

async fn slow() -> Json<Value> {
    tokio::time::sleep(Duration::from_secs(10)).await;
    Json(json!({}))
}

fn tool_app() -> Router {
    Router::new()
        .route("/lookup", post(echo).put(echo))
        .route("/search", get(query_echo))
        .route("/boom", post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "kaboom: database is down") }))
        .route("/notjson", post(|| async { "<html>hi</html>" }))
        .route("/empty", post(|| async { StatusCode::NO_CONTENT }))
        .route("/slow", post(slow))
}

#[tokio::test]
async fn http_tool_post_sends_json_and_context_headers() {
    let base = serve(tool_app()).await;
    let h = host(json!({ "tools": {
        "lookup_invoice": { "http": { "url": format!("{base}/lookup"), "headers": { "Authorization": "Bearer s3cret" } } },
        "put_tool": { "http": { "method": "put", "url": format!("{base}/lookup") } }
    }}));
    let cx = cx();
    let out = h.call_tool("lookup_invoice", json!({"invoice_id": "inv-1", "n": 2}), &cx).await.unwrap();
    assert_eq!(out["body"], json!({"invoice_id": "inv-1", "n": 2}));
    assert_eq!(out["traceparent"], json!("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"));
    assert_eq!(out["run_id"], json!(cx.run_id.to_string()));
    assert_eq!(out["step"], json!("lookup"));
    assert_eq!(out["auth"], json!("Bearer s3cret"));
    assert_eq!(out["content_type"], json!("application/json"));

    let out = h.call_tool("put_tool", json!({"a": 1}), &cx).await.unwrap();
    assert_eq!(out["body"], json!({"a": 1}));

    // No traceparent when tracing is off.
    let plain = Cx::new(RunId::new(), StepId::new("s"));
    let out = h.call_tool("lookup_invoice", json!({}), &plain).await.unwrap();
    assert_eq!(out["traceparent"], Value::Null);
}

#[tokio::test]
async fn http_tool_get_sends_scalars_as_query() {
    let base = serve(tool_app()).await;
    let h = host(json!({ "tools": { "search": { "http": { "method": "GET", "url": format!("{base}/search") } } } }));
    let out = h
        .call_tool(
            "search",
            json!({"q": "refund policy", "limit": 3, "exact": true, "tags": ["a", "b"], "skip": null}),
            &cx(),
        )
        .await
        .unwrap();
    assert_eq!(
        out["pairs"],
        json!([["exact", "true"], ["limit", "3"], ["q", "refund policy"], ["tags", "a"], ["tags", "b"]])
    );
    assert_eq!(out["step"], json!("lookup"));

    let err = h.call_tool("search", json!({"filter": {"a": 1}}), &cx()).await.unwrap_err();
    assert!(matches!(err, HostError::Failed { .. }), "{err:?}");
}

/// A host whose tools each fail (or answer oddly) in their own way.
async fn odd_tools_host() -> ConfigHost {
    let base = serve(tool_app()).await;
    host(json!({ "tools": {
        "boom": { "http": { "url": format!("{base}/boom") } },
        "notjson": { "http": { "url": format!("{base}/notjson") } },
        "empty": { "http": { "url": format!("{base}/empty") } },
        "missing": { "http": { "url": format!("{base}/nope") } },
        "refused": { "http": { "url": "http://127.0.0.1:1/x" } }
    }}))
}

/// The call fails with a message that contains each of `expected`.
#[rstest]
#[case::server_error(
    "boom",
    &["500", "kaboom: database is down", "tool `boom`"]
)]
#[case::not_json("notjson", &["not JSON", "<html>"])]
#[case::not_found("missing", &["404"])]
#[case::connection_refused("refused", &[])]
#[tokio::test]
async fn http_tool_errors(#[case] tool: &str, #[case] expected: &[&str]) {
    let h = odd_tools_host().await;
    let err = h.call_tool(tool, json!({}), &cx()).await.unwrap_err();
    let HostError::Failed { message } = &err else { panic!("expected Failed, got {err:?}") };
    for part in expected {
        assert!(message.contains(part), "missing `{part}` in: {message}");
    }
}

#[tokio::test]
async fn http_tool_empty_response_is_null() {
    let h = odd_tools_host().await;
    assert_eq!(h.call_tool("empty", json!({}), &cx()).await.unwrap(), Value::Null);
}

#[tokio::test]
async fn unknown_tool_is_not_registered() {
    let h = odd_tools_host().await;
    let err = h.call_tool("unknown", json!({}), &cx()).await.unwrap_err();
    assert_eq!(err, HostError::NotRegistered { what: "tool".into(), name: "unknown".into() });
}

/// `deadline_in`: the step deadline, from now.
#[rstest]
// The target's own timeout.
#[case::target_timeout("slow_short", None)]
// The step deadline, when sooner than the target's timeout (or when it has none).
#[case::step_deadline_before_target_timeout("slow_long", Some(Duration::from_millis(200)))]
#[case::step_deadline_without_target_timeout("slow_none", Some(Duration::from_millis(200)))]
// An expired deadline fails without a request.
#[case::expired_deadline("slow_long", Some(Duration::ZERO))]
#[tokio::test]
async fn http_tool_timeouts(#[case] tool: &str, #[case] deadline_in: Option<Duration>) {
    let base = serve(tool_app()).await;
    let h = host(json!({ "tools": {
        "slow_short": { "http": { "url": format!("{base}/slow"), "timeout": "200ms" } },
        "slow_long": { "http": { "url": format!("{base}/slow"), "timeout": "30s" } },
        "slow_none": { "http": { "url": format!("{base}/slow") } }
    }}));
    let mut c = cx();
    c.deadline = deadline_in.map(|d| Instant::now() + d);
    let t0 = Instant::now();
    assert_eq!(h.call_tool(tool, json!({}), &c).await.unwrap_err(), HostError::Timeout, "{tool}");
    assert!(t0.elapsed() < Duration::from_secs(3), "{tool}");
}

#[tokio::test]
async fn http_tool_cancellation() {
    let base = serve(tool_app()).await;
    let h = host(json!({ "tools": { "slow": { "http": { "url": format!("{base}/slow") } } } }));

    let c = cx();
    let token = c.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        token.cancel();
    });
    let t0 = Instant::now();
    assert_eq!(h.call_tool("slow", json!({}), &c).await.unwrap_err(), HostError::Cancelled);
    assert!(t0.elapsed() < Duration::from_secs(3));

    // Already cancelled.
    assert_eq!(h.call_tool("slow", json!({}), &c).await.unwrap_err(), HostError::Cancelled);
}

// ----- handlers ----------------------------------------------------------------------

type Pairs = Arc<Mutex<Vec<(Value, Value)>>>;

#[tokio::test]
async fn http_handler_returns_a_state_patch() {
    let seen: Pairs = Arc::default();
    let app = Router::new()
        .route(
            "/load_customer",
            post(|State(seen): State<Pairs>, headers: HeaderMap, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body.clone(), header(&headers, "x-agenz-step")));
                let id = body["input"]["customer_id"].clone();
                Json(json!({ "customer": { "id": id, "tier": "gold" }, "visits": body["state"]["visits"] }))
            }),
        )
        .route("/writes", post(|| async { Json(json!({ "writes": [{ "field": "a", "value": 1 }] })) }))
        .route("/bad", post(|| async { Json(json!("not a patch")) }))
        .with_state(seen.clone());
    let base = serve(app).await;
    let h = host(json!({ "handlers": {
        "load_customer": { "http": { "url": format!("{base}/load_customer") } },
        "writes": { "http": { "url": format!("{base}/writes") } },
        "bad": { "http": { "url": format!("{base}/bad") } }
    }}));

    let run_id = RunId::new();
    let view = StateView {
        state: serde_json::Map::from_iter([("visits".to_string(), json!(3))]),
        input: serde_json::Map::from_iter([("customer_id".to_string(), json!("c1"))]),
        run_id: Some(run_id),
    };
    let patch = h.run_custom("load_customer", view, &cx()).await.unwrap();
    let mut writes = patch.writes.clone();
    writes.sort_by(|a, b| a.field.cmp(&b.field));
    assert_eq!(
        writes,
        vec![Write::new("customer", json!({"id": "c1", "tier": "gold"})), Write::new("visits", json!(3))]
    );
    let (body, step) = seen.lock().unwrap()[0].clone();
    assert_eq!(
        body,
        json!({ "state": { "visits": 3 }, "input": { "customer_id": "c1" }, "run_id": run_id.to_string() })
    );
    assert_eq!(step, json!("lookup"));

    let patch = h.run_custom("writes", StateView::default(), &cx()).await.unwrap();
    assert_eq!(patch.writes, vec![Write::new("a", json!(1))]);

    let err = h.run_custom("bad", StateView::default(), &cx()).await.unwrap_err();
    assert!(matches!(&err, HostError::Failed { message } if message.contains("handler `bad`")), "{err:?}");

    let err = h.run_custom("nope", StateView::default(), &cx()).await.unwrap_err();
    assert_eq!(err, HostError::NotRegistered { what: "handler".into(), name: "nope".into() });
}

// ----- hooks -------------------------------------------------------------------------

type Seen = Arc<Mutex<Vec<(Value, HeaderMap)>>>;

fn webhook_app(seen: Seen) -> Router {
    Router::new()
        .route(
            "/asks",
            post(|State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body, headers));
                StatusCode::ACCEPTED
            }),
        )
        .route("/down", post(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .route("/slow", post(slow))
        .with_state(seen)
}

fn webhooks_host(base: &str) -> ConfigHost {
    host(json!({ "hooks": {
        "review_queue": { "webhook": { "url": format!("{base}/asks"), "headers": { "X-Token": "t" } } },
        "down": { "webhook": { "url": format!("{base}/down") } },
        "slow": { "webhook": { "url": format!("{base}/slow"), "timeout": "200ms" } },
        "unreachable": { "webhook": { "url": "http://127.0.0.1:1/asks" } }
    }}))
}

#[tokio::test]
async fn webhook_hook_notifies_then_defers() {
    let seen: Seen = Arc::default();
    let base = serve(webhook_app(seen.clone())).await;
    let h = webhooks_host(&base);
    let c = cx();
    let req = ask("review_queue", c.run_id);
    assert_eq!(h.ask_human("review_queue", &req, &c).await.unwrap(), HumanReply::Defer);
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let (body, headers) = &seen[0];
        assert_eq!(body, &serde_json::to_value(&req).unwrap());
        assert_eq!(header(headers, "x-token"), json!("t"));
        assert_eq!(header(headers, "x-agenz-run-id"), json!(c.run_id.to_string()));
        assert!(header(headers, "traceparent").is_string());
    }
}

/// Failures are logged and still defer.
#[rstest]
#[case::error_status("down")]
#[case::timeout("slow")]
#[case::unreachable("unreachable")]
#[tokio::test]
async fn failing_webhook_still_defers(#[case] hook: &str) {
    let seen: Seen = Arc::default();
    let base = serve(webhook_app(seen.clone())).await;
    let h = webhooks_host(&base);
    let c = cx();
    let t0 = Instant::now();
    assert_eq!(h.ask_human(hook, &ask(hook, c.run_id), &c).await.unwrap(), HumanReply::Defer, "{hook}");
    assert!(t0.elapsed() < Duration::from_secs(3), "{hook}");
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[rstest]
#[case::builtin_defer("defer")]
#[case::named_but_unconfigured("review_queue")]
#[case::anything("anything")]
#[tokio::test]
async fn unknown_hooks_defer(#[case] hook: &str) {
    let h = host(json!({}));
    let c = cx();
    assert_eq!(h.ask_human(hook, &ask(hook, c.run_id), &c).await.unwrap(), HumanReply::Defer);
    assert_eq!(h.registry().hooks, ["defer"]);
}

/// `default_hook` may route unknown hooks to a configured webhook; `notified` says whether
/// the webhook received the ask.
#[rstest]
#[case::unknown_goes_to_default("someone", true)]
#[case::configured_defer_hook("quiet", false)]
#[case::builtin_defer("defer", false)]
#[tokio::test]
async fn default_hook_routes_unknown_hooks(#[case] hook: &str, #[case] notified: bool) {
    let seen: Seen = Arc::default();
    let base = serve(webhook_app(seen.clone())).await;
    let h = host(json!({
        "hooks": { "notify": { "webhook": { "url": format!("{base}/asks") } }, "quiet": "defer" },
        "default_hook": "notify"
    }));
    let c = cx();
    assert_eq!(h.ask_human(hook, &ask(hook, c.run_id), &c).await.unwrap(), HumanReply::Defer);
    let seen = seen.lock().unwrap();
    let expected = if notified { vec![json!(hook)] } else { vec![] };
    assert_eq!(seen.iter().map(|(b, _)| b["hook"].clone()).collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn custom_llm_is_unavailable() {
    let h = host(json!({}));
    let err = h.custom_llm("proxy", ChatRequest::default(), &cx()).await.unwrap_err();
    assert_eq!(err, GatewayError::Config("custom adapters are not available in server mode".into()));
}

// ----- MCP: modern (2026-07-28) ------------------------------------------------------

#[derive(Default)]
struct McpLog {
    methods: Vec<String>,
    headers: Vec<HeaderMap>,
    bodies: Vec<Value>,
}

type Log = Arc<Mutex<McpLog>>;

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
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

fn modern_app(log: Log) -> Router {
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

fn version_fallback_app(log: Log) -> Router {
    Router::new().route("/mcp", post(version_fallback_mcp)).with_state(log)
}

/// The era is settled by the first call: `tool` is called twice with the same outcome
/// (`Err` holds text the failure message contains), then the methods the server saw are
/// checked.
#[rstest]
// A modern server's request error (HTTP 400, -32602) is reported, not taken for a legacy
// server, even on the first call.
#[case::modern_request_errors_do_not_switch_eras(
    modern_app,
    "strict",
    Err("Invalid params: missing q"),
    &["tools/call", "tools/call"]
)]
// A legacy-only server's -32022 answer to the modern probe falls back to the legacy handshake.
#[case::version_error_falls_back_to_legacy(
    version_fallback_app,
    "t",
    Ok(json!("plain words")),
    &["tools/call", "initialize", "notifications/initialized", "tools/call", "tools/call"]
)]
#[tokio::test]
async fn mcp_era_detection(
    #[case] app: fn(Log) -> Router,
    #[case] tool: &str,
    #[case] expected: Result<Value, &str>,
    #[case] methods: &[&str],
) {
    let log: Log = Arc::default();
    let base = serve(app(log.clone())).await;
    let h = host(json!({ "tools": { tool: { "mcp": { "server": format!("{base}/mcp"), "tool": tool } } } }));
    for _ in 0..2 {
        match (&expected, h.call_tool(tool, json!({}), &cx()).await) {
            (Ok(want), Ok(got)) => assert_eq!(&got, want),
            (Err(text), Err(HostError::Failed { message })) => assert!(message.contains(text), "{message}"),
            (_, got) => panic!("expected {expected:?}, got {got:?}"),
        }
    }
    assert_eq!(log.lock().unwrap().methods, methods);
}

/// An endpoint that speaks neither era: the error says what each attempt got.
#[tokio::test]
async fn mcp_neither_era() {
    let base = serve(Router::new().route("/other", post(|| async { "x" }))).await;
    let h = host(json!({ "tools": { "t": { "mcp": { "server": format!("{base}/mcp"), "tool": "t" } } } }));
    let HostError::Failed { message } = h.call_tool("t", json!({}), &cx()).await.unwrap_err() else { panic!() };
    assert!(message.contains("initialize") && message.contains("2026-07-28") && message.contains("404"), "{message}");
}

#[tokio::test]
async fn mcp_modern_server() {
    let log: Log = Arc::default();
    let base = serve(modern_app(log.clone())).await;
    let server = format!("{base}/mcp");
    let h = host(json!({ "tools": {
        "search_docs": { "mcp": { "server": server, "tool": "search", "headers": { "Authorization": "Bearer m" } } },
        "notes": { "mcp": { "server": server, "tool": "notes", "headers": { "Authorization": "Bearer m" } } },
        "regional": { "mcp": { "server": server, "tool": "regional", "headers": { "Authorization": "Bearer m" } } },
        "fails": { "mcp": { "server": server, "tool": "fails", "headers": { "Authorization": "Bearer m" } } },
        "ghost": { "mcp": { "server": server, "tool": "ghost", "headers": { "Authorization": "Bearer m" } } }
    }}));
    let c = cx();

    // structuredContent wins.
    let out = h.call_tool("search_docs", json!({"query": "refunds"}), &c).await.unwrap();
    assert_eq!(out, json!({"hits": 1, "query": "refunds"}));
    // SSE response; a single JSON text block is parsed.
    assert_eq!(h.call_tool("notes", Value::Null, &c).await.unwrap(), json!({"notes": ["a", "b"]}));
    // x-mcp-header: the first call is refused, the client reads tools/list and retries.
    assert_eq!(h.call_tool("regional", json!({"region": "eu-west", "q": "x"}), &c).await.unwrap(), json!("eu result"));
    assert_eq!(h.call_tool("regional", json!({"region": "us", "q": "y"}), &c).await.unwrap(), json!("eu result"));
    // isError and JSON-RPC errors fail.
    let HostError::Failed { message } = h.call_tool("fails", json!({}), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("rate limit exceeded"), "{message}");
    let HostError::Failed { message } = h.call_tool("ghost", json!({}), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("Unknown tool"), "{message}");

    let l = log.lock().unwrap();
    assert!(!l.methods.iter().any(|m| m == "initialize"), "{:?}", l.methods);
    assert_eq!(
        l.methods,
        [
            "tools/call",
            "tools/call",
            "tools/call",
            "tools/list",
            "tools/call",
            "tools/call",
            "tools/call",
            "tools/call"
        ]
    );
    let first = &l.headers[0];
    assert_eq!(header(first, "mcp-name"), json!("search"));
    assert_eq!(header(first, "authorization"), json!("Bearer m"));
    assert!(header(first, "accept").as_str().unwrap().contains("text/event-stream"));
    assert!(first.get("mcp-session-id").is_none());
    assert_eq!(l.bodies[0]["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"], json!("agenz"));
    // The second regional call sent the param header straight away.
    assert_eq!(header(&l.headers[5], "mcp-param-region"), json!("us"));
}

// ----- MCP: legacy (2025-11-25) ------------------------------------------------------

#[derive(Default)]
struct LegacyState {
    log: Vec<String>,
    sessions: Vec<String>,
    initializes: usize,
    expire_next: bool,
}

type Legacy = Arc<Mutex<LegacyState>>;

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
    let headers = headers.clone();
    let msg = msg.clone();
    let method = msg["method"].as_str().unwrap_or("").to_string();
    let id = msg["id"].clone();
    let session = header(&headers, "mcp-session-id");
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
    if header(&headers, "mcp-protocol-version") != json!("2025-11-25") {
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

#[tokio::test]
async fn mcp_legacy_server() {
    let st: Legacy = Arc::default();
    let base = serve(Router::new().route("/mcp", post(legacy_mcp)).with_state(st.clone())).await;
    let h = Arc::new(host(json!({ "tools": {
        "echo": { "mcp": { "server": format!("{base}/mcp"), "tool": "echo" } },
        "slow": { "mcp": { "server": format!("{base}/mcp"), "tool": "slow" } }
    }})));
    let c = cx();

    let out = h.call_tool("echo", json!({"x": 1}), &c).await.unwrap();
    assert_eq!(out, json!({"echo": {"x": 1}}));
    {
        let s = st.lock().unwrap();
        // Modern probe refused, then the legacy handshake, then the call; the ping on
        // the stream was answered.
        assert_eq!(
            s.log,
            ["tools/call", "initialize", "notifications/initialized", "tools/call", "response:\"srv-ping-1\""]
        );
    }

    // The era and session are cached: concurrent calls reuse them.
    let calls = (0..5).map(|i| {
        let (h, c) = (h.clone(), c.clone());
        tokio::spawn(async move { h.call_tool("echo", json!({"i": i}), &c).await })
    });
    for (i, call) in calls.enumerate() {
        assert_eq!(call.await.unwrap().unwrap(), json!({"echo": {"i": i}}));
    }
    assert_eq!(st.lock().unwrap().initializes, 1);

    // An expired session (404) re-initializes once.
    st.lock().unwrap().expire_next = true;
    assert_eq!(h.call_tool("echo", json!({"y": 2}), &c).await.unwrap(), json!({"echo": {"y": 2}}));
    assert_eq!(st.lock().unwrap().initializes, 2);

    // Cancelling a legacy call sends notifications/cancelled.
    let c2 = cx();
    let token = c2.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        token.cancel();
    });
    let t0 = Instant::now();
    assert_eq!(h.call_tool("slow", json!({}), &c2).await.unwrap_err(), HostError::Cancelled);
    assert!(t0.elapsed() < Duration::from_secs(3));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !st.lock().unwrap().log.iter().any(|m| m == "notifications/cancelled") {
        assert!(Instant::now() < deadline, "no notifications/cancelled: {:?}", st.lock().unwrap().log);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // And the timeout applies to MCP tools too.
    let h2 = host(
        json!({ "tools": { "slow": { "mcp": { "server": format!("{base}/mcp"), "tool": "slow", "timeout": "300ms" } } } }),
    );
    let t0 = Instant::now();
    assert_eq!(h2.call_tool("slow", json!({}), &cx()).await.unwrap_err(), HostError::Timeout);
    assert!(t0.elapsed() < Duration::from_secs(3));
}
