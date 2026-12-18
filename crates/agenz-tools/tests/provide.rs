//! `ConfigHost`: the server config's `provide:` block.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_model::{Channel, channel_kind};
use agenz_model::{ChatRequest, GatewayError, HostError, PersonDecl, RunId, StepId, Value, json};
use agenz_ports::{Cx, Host, HumanReply, StateView};
use agenz_tools::{ConfigHost, PersonSource, ProvideConfig, ToolSource};
use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use common::*;
use rstest::rstest;

fn host(cfg: Value) -> ConfigHost {
    let cfg: ProvideConfig = serde_json::from_value(cfg).expect("config deserializes");
    ConfigHost::new(cfg).expect("config is valid")
}

// ----- config ------------------------------------------------------------------------

#[test]
fn config_deserializes_from_server_yaml_shape() {
    // From text, so document order is kept (as it is from YAML).
    let cfg: ProvideConfig = serde_json::from_str(
        r#"{
        "tools": {
            "lookup_invoice": { "http": { "method": "POST", "url": "https://billing.internal/lookup", "timeout": "5s" } },
            "send_email": { "http": "https://mail.internal/send", "description": "Send an e-mail",
                            "input_schema": { "type": "object" } },
            "search_docs": { "mcp": { "server": "https://docs-mcp.internal/mcp", "tool": "search" } }
        },
        "handlers": { "log_conversation": { "http": { "url": "https://crm.internal/log" } } },
        "people": { "customer": "pause", "admin": { "http": { "url": "https://ops.internal/approvals" } } }
    }"#,
    )
    .unwrap();
    assert_eq!(cfg.tools["send_email"].description.as_deref(), Some("Send an e-mail"));
    assert_eq!(cfg.people["customer"], PersonSource::Pause);
    assert_eq!(ToolSource::http("https://x").http, Some(json!("https://x")));

    let h = ConfigHost::new(cfg).unwrap();
    let reg = h.registry();
    assert_eq!(
        reg.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["lookup_invoice", "send_email", "search_docs"]
    );
    assert_eq!(reg.tools[1].description.as_deref(), Some("Send an e-mail"));
    assert_eq!(reg.tools[1].input_schema, Some(json!({"type": "object"})));
    assert_eq!(reg.handlers, ["log_conversation"]);
    assert_eq!(reg.people, ["customer", "admin"]);
    assert!(reg.adapters.is_empty());
}

/// Typos in the config's shape are refused when it is read.
#[rstest]
#[case::unknown_section(json!({ "tool": {} }))]
#[case::unknown_tool_key(json!({ "tools": { "x": { "http": "http://a", "descripton": "d" } } }))]
#[case::unknown_handler_key(json!({ "handlers": { "h": { "htp": "http://a" } } }))]
#[case::unknown_person_kind(json!({ "people": { "p": "cli" } }))]
fn shape_errors(#[case] cfg: Value) {
    assert!(serde_json::from_value::<ProvideConfig>(cfg).is_err());
}

/// One config with a problem in every entry; each is reported where it is written.
#[rstest]
#[case::tool_url_not_a_url("provide.tools.a.http: invalid url")]
#[case::tool_unknown_option("provide.tools.b.http: unknown option `timout`")]
#[case::mcp_server_not_http("provide.tools.c.mcp: invalid url `ftp://x`")]
#[case::mcp_command_belongs_in_the_agent_file("provide.tools.d.mcp: MCP servers started with `command`")]
#[case::tool_with_two_runners("provide.tools.e: give one of `http` and `mcp`")]
#[case::handler_using_get("provide.handlers.h.http: a handler receives")]
#[case::person_without_url("provide.people.p.http: `url` is required")]
fn invalid_config_reports_every_problem(#[case] part: &str) {
    let cfg: ProvideConfig = serde_json::from_value(json!({
        "tools": {
            "a": { "http": { "url": "not a url" } },
            "b": { "http": { "url": "http://x", "timout": "5s" } },
            "c": { "mcp": { "server": "ftp://x", "tool": "t" } },
            "d": { "mcp": { "command": ["srv"], "tool": "t" } },
            "e": { "http": "http://x", "mcp": { "server": "http://x", "tool": "t" } },
            "ok": { "http": "http://x" }
        },
        "handlers": { "h": { "http": { "method": "GET", "url": "http://x" } } },
        "people": { "p": { "http": { "method": "POST" } }, "q": "pause" }
    }))
    .unwrap();
    let err = ConfigHost::new(cfg).unwrap_err();
    assert_eq!(err.0.len(), 7, "{err}");
    assert!(err.to_string().contains(part), "missing `{part}` in: {err}");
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
        .route("/text", post(|| async { "<html>hi</html>" }))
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
    assert_eq!(out["traceparent"], json!(TRACEPARENT));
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

/// A host whose tools each answer in their own way.
async fn odd_tools_host() -> ConfigHost {
    let base = serve(tool_app()).await;
    host(json!({ "tools": {
        "boom": { "http": format!("{base}/boom") },
        "text": { "http": format!("{base}/text") },
        "empty": { "http": format!("{base}/empty") },
        "missing": { "http": format!("{base}/nope") },
        "refused": { "http": "http://127.0.0.1:1/x" }
    }}))
}

/// A 2xx body is the result: JSON when it parses, else text; empty is `null`.
#[rstest]
#[case::text_body("text", json!("<html>hi</html>"))]
#[case::empty_body("empty", Value::Null)]
#[tokio::test]
async fn http_tool_results(#[case] tool: &str, #[case] want: Value) {
    let h = odd_tools_host().await;
    assert_eq!(h.call_tool(tool, json!({}), &cx()).await.unwrap(), want);
}

/// The call fails with a message that contains each of `expected`.
#[rstest]
#[case::server_error("boom", &["500", "kaboom: database is down", "tool `boom`"])]
#[case::not_found("missing", &["404"])]
#[case::connection_refused("refused", &["tool `refused`"])]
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
async fn unknown_names_are_not_registered() {
    let h = odd_tools_host().await;
    let err = h.call_tool("unknown", json!({}), &cx()).await.unwrap_err();
    assert_eq!(err, HostError::NotRegistered { what: "tool".into(), name: "unknown".into() });
    let err = h.run_handler("nope", Value::Null, StateView::default(), &cx()).await.unwrap_err();
    assert_eq!(err, HostError::NotRegistered { what: "handler".into(), name: "nope".into() });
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
    let h = host(json!({ "tools": { "slow": { "http": format!("{base}/slow") } } }));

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

type Seen = Arc<Mutex<Vec<(Value, Value)>>>;

/// A handler gets `{input, state, context, run_id}`; its body is the step's result.
#[rstest]
#[case::json_result("/customer", json!({ "id": "c1", "tier": "gold", "visits": 3, "plan": "pro" }))]
#[case::text_result("/text", json!("logged"))]
#[case::empty_result("/empty", Value::Null)]
#[tokio::test]
async fn http_handlers(#[case] path: &str, #[case] want: Value) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route(
            "/customer",
            post(|State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body.clone(), header(&headers, "x-agenz-step")));
                Json(json!({
                    "id": body["input"]["customer_id"], "tier": "gold",
                    "visits": body["state"]["visits"], "plan": body["context"]["plan"],
                }))
            }),
        )
        .route(
            "/text",
            post(|State(seen): State<Seen>, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body, Value::Null));
                "logged"
            }),
        )
        .route(
            "/empty",
            post(|State(seen): State<Seen>, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body, Value::Null));
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(seen.clone());
    let base = serve(app).await;
    let h = host(json!({ "handlers": { "load": { "http": format!("{base}{path}") } } }));

    let run_id = RunId::new();
    let view = StateView {
        state: serde_json::Map::from_iter([("visits".to_string(), json!(3))]),
        input: "hello".into(),
        context: serde_json::Map::from_iter([("plan".to_string(), json!("pro"))]),
        run_id: Some(run_id),
    };
    let out = h.run_handler("load", json!({ "customer_id": "c1" }), view, &cx()).await.unwrap();
    assert_eq!(out, want);
    let (body, _) = seen.lock().unwrap()[0].clone();
    assert_eq!(
        body,
        json!({ "input": { "customer_id": "c1" }, "state": { "visits": 3 }, "context": { "plan": "pro" },
                "run_id": run_id.to_string() })
    );
}

#[tokio::test]
async fn handler_errors_name_the_handler() {
    let base = serve(tool_app()).await;
    let h = host(json!({ "handlers": { "bad": { "http": format!("{base}/boom") } } }));
    let err = h.run_handler("bad", Value::Null, StateView::default(), &cx()).await.unwrap_err();
    assert!(matches!(&err, HostError::Failed { message } if message.contains("handler `bad`")), "{err:?}");
}

// ----- people ------------------------------------------------------------------------

fn declared(name: &str) -> PersonDecl {
    PersonDecl {
        name: name.into(),
        channel: Channel { kind: channel_kind::APP.into(), config_src: Value::Null, config: Value::Null },
        implicit: false,
    }
}

/// `pause` and people `provide:` does not name defer; `http` asks over the channel.
#[rstest]
#[case::pause("customer", HumanReply::Defer, 0)]
#[case::not_provided("stranger", HumanReply::Defer, 0)]
#[case::http_answers("admin", HumanReply::Answer(json!("Approve")), 1)]
#[tokio::test]
async fn people(#[case] who: &str, #[case] want: HumanReply, #[case] posts: usize) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route(
            "/asks",
            post(|State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                seen.lock().unwrap().push((body, header(&headers, "idempotency-key")));
                Json(json!({ "answer": "Approve" }))
            }),
        )
        .with_state(seen.clone());
    let base = serve(app).await;
    let h = host(json!({ "people": { "customer": "pause", "admin": { "http": format!("{base}/asks") } } }));
    let c = cx();
    let req = ask(who, c.run_id);
    assert_eq!(h.ask_person(&declared(who), &req, &c).await.unwrap(), want);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), posts);
    if let Some((body, key)) = seen.first() {
        assert_eq!(body, &serde_json::to_value(&req).unwrap());
        assert_eq!(key, &json!(format!("{}/decide", c.run_id)));
    }
}

// ----- what server mode does not offer ----------------------------------------------

#[tokio::test]
async fn custom_llm_is_unavailable() {
    let h = host(json!({}));
    let err = h.custom_llm("proxy", ChatRequest::default(), &cx()).await.unwrap_err();
    assert!(matches!(&err, GatewayError::Config(m) if m.contains("`proxy`")), "{err:?}");
}

// ----- MCP ---------------------------------------------------------------------------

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

#[tokio::test]
async fn mcp_legacy_server() {
    let st: Legacy = Arc::default();
    let base = serve(legacy_app(st.clone())).await;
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
