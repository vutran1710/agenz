//! `FileTools`: tools the agent file says how to run, by `command`, `http` or `mcp`.

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_model::{HostError, ToolDecl, ToolRunner, Value, json};
use agenz_tools::{EnvLookup, FileTools, FileToolsOptions};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use common::*;
use rstest::rstest;

/// The process environment, plus `AGENZ_TEST_VAR=v`.
fn env() -> EnvLookup {
    Arc::new(|k| if k == "AGENZ_TEST_VAR" { Some("v".into()) } else { std::env::var(k).ok() })
}

fn options(allow_commands: bool) -> FileToolsOptions {
    FileToolsOptions { allow_commands, env: Some(env()) }
}

fn tools(decls: &[ToolDecl], folder: &Path) -> FileTools {
    FileTools::from_tools(decls, folder, options(true)).expect("tools are valid")
}

/// Wait until `f` holds, for at most 3 seconds.
async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ----- config ------------------------------------------------------------------------

/// Each problem is reported at `tools.<name>.<runner>`.
#[rstest]
#[case::command_empty(ToolRunner::Command, json!({"command": []}), true, "tools.t.command: `command` must be a non-empty list")]
#[case::command_as_shell_line(ToolRunner::Command, json!({"command": "./bin/x lookup"}), true, "runs no shell")]
#[case::command_not_strings(ToolRunner::Command, json!({"command": ["sh", 1]}), true, "list of strings")]
#[case::program_missing(ToolRunner::Command, json!({"command": ["./bin/nope"]}), true, "`./bin/nope` does not exist")]
#[case::cwd_missing(ToolRunner::Command, json!({"command": ["sh"], "cwd": "./nope"}), true, "`cwd`: `./nope` is not a directory")]
#[case::env_not_a_list(ToolRunner::Command, json!({"command": ["sh"], "env": "HOME"}), true, "`env` must be a list")]
#[case::env_with_value(ToolRunner::Command, json!({"command": ["sh"], "env": ["A=1"]}), true, "`env` lists variable names")]
#[case::command_unknown_option(ToolRunner::Command, json!({"command": ["sh"], "shell": true}), true, "unknown option `shell`")]
#[case::commands_not_allowed(ToolRunner::Command, json!({"command": ["sh"]}), false, "tools.t.command: commands are not allowed")]
#[case::config_missing(ToolRunner::Command, Value::Null, true, "config is missing")]
#[case::http_without_url(ToolRunner::Http, json!({"method": "POST"}), true, "tools.t.http: `url` is required")]
#[case::http_body_option(ToolRunner::Http, json!({"url": "http://x", "json": {}}), true, "`json` is not taken")]
#[case::http_retry_option(ToolRunner::Http, json!({"url": "http://x", "retry": {}}), true, "unknown option `retry`")]
#[case::mcp_without_tool(ToolRunner::Mcp, json!({"server": "http://x"}), true, "tools.t.mcp: `tool` must name")]
#[case::mcp_server_and_command(ToolRunner::Mcp, json!({"server": "http://x", "command": ["sh"], "tool": "t"}), true, "not both")]
#[case::mcp_neither(ToolRunner::Mcp, json!({"tool": "t"}), true, "give `server`")]
#[case::mcp_stdio_not_allowed(ToolRunner::Mcp, json!({"command": ["sh"], "tool": "t"}), false, "tools.t.mcp: MCP servers started with `command` are not allowed")]
#[case::mcp_stdio_unknown_option(ToolRunner::Mcp, json!({"command": ["sh"], "tool": "t", "headers": {}}), true, "unknown option `headers`")]
fn config_errors(#[case] runner: ToolRunner, #[case] config: Value, #[case] allow: bool, #[case] needle: &str) {
    let dir = temp_dir("config");
    let err = FileTools::from_tools(&[tool("t", runner, config)], &dir, options(allow)).unwrap_err();
    assert!(err.to_string().contains(needle), "missing `{needle}` in: {err}");
}

#[test]
fn every_problem_is_reported_and_app_tools_are_skipped() {
    let dir = temp_dir("config");
    let decls = [
        tool("a", ToolRunner::Command, json!({"command": []})),
        tool("b", ToolRunner::Http, json!("not a url")),
        tool("c", ToolRunner::App, Value::Null),
    ];
    let err = FileTools::from_tools(&decls, &dir, options(true)).unwrap_err();
    assert_eq!(err.0.iter().map(|e| e.at.as_str()).collect::<Vec<_>>(), ["tools.a.command", "tools.b.http"]);

    let ok = tools(&[tool("c", ToolRunner::App, Value::Null), tool("d", ToolRunner::Http, json!("http://x"))], &dir);
    assert_eq!(ok.names().collect::<Vec<_>>(), ["d"]);
    assert!(!ok.contains("c"));
}

// ----- command -----------------------------------------------------------------------

/// The agent folder for a command test: `bin/t` holds `script`, `work/` exists.
#[cfg(unix)]
fn command_folder(script: &str) -> PathBuf {
    let dir = temp_dir("command");
    common::script(&dir.join("bin/t"), &format!("#!/bin/sh\n{script}\n"));
    std::fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// `config` is merged into `{command: ["./bin/t"]}`; `Err` lists text the error holds.
#[cfg(unix)]
#[rstest]
#[case::input_on_stdin_json_result("cat", json!({}), json!({"a": [1, 2]}), Ok(json!({"a": [1, 2]})))]
#[case::text_result("printf 'hello world\\n'", json!({}), Value::Null, Ok(json!("hello world")))]
#[case::no_output_is_null("true", json!({}), Value::Null, Ok(Value::Null))]
#[case::args(r#"printf '%s-%s' "$1" "$2""#, json!({"command": ["./bin/t", "a b", "c"]}), Value::Null, Ok(json!("a b-c")))]
#[case::only_listed_env(
    r#"printf '%s|%s|%s' "${AGENZ_TEST_VAR:-unset}" "${HOME:-unset}" "${PATH:+path}""#,
    json!({"env": ["AGENZ_TEST_VAR"]}),
    Value::Null,
    Ok(json!("v|unset|path"))
)]
#[case::cwd_defaults_to_the_agent_folder("basename \"$PWD\"", json!({}), Value::Null, Ok(json!("FOLDER")))]
#[case::cwd_is_relative_to_the_agent_folder("basename \"$PWD\"", json!({"cwd": "./work"}), Value::Null, Ok(json!("work")))]
#[case::bare_names_are_found_on_path("", json!({"command": ["sh", "-c", "printf ok"]}), Value::Null, Ok(json!("ok")))]
#[case::non_zero_exit(
    "echo 'db is down' >&2; exit 3",
    json!({}),
    Value::Null,
    Err(&["tool `t`", "exited with status 3", "db is down"][..])
)]
#[case::program_not_found("", json!({"command": ["agenz-no-such-program"]}), Value::Null, Err(&["cannot start"][..]))]
#[tokio::test]
async fn command_tools(
    #[case] script: &str,
    #[case] config: Value,
    #[case] input: Value,
    #[case] want: Result<Value, &[&str]>,
) {
    let dir = command_folder(script);
    let mut c = json!({"command": ["./bin/t"]});
    c.as_object_mut().unwrap().extend(config.as_object().unwrap().clone());
    let t = tools(&[tool("t", ToolRunner::Command, c)], &dir);
    let got = t.call("t", input, &cx()).await;
    let folder = dir.file_name().unwrap().to_string_lossy().to_string();
    match (got, want) {
        (Ok(v), Ok(w)) if w == json!("FOLDER") => assert_eq!(v, json!(folder)),
        (Ok(v), Ok(w)) => assert_eq!(v, w),
        (Err(HostError::Failed { message }), Err(parts)) => {
            for p in parts {
                assert!(message.contains(p), "missing `{p}` in: {message}");
            }
        }
        (got, want) => panic!("got {got:?}, want {want:?}"),
    }
}

/// The `PATH` a program gets: the agent environment's when it sets one, else the
/// process's, so a program named bare is found even when an app passes only its own
/// variables (`env: { KEY: ... }`).
#[cfg(unix)]
#[rstest]
#[case::agent_env_sets_path(Some("/agenz-test-path:/bin:/usr/bin"), Some("/agenz-test-path:/bin:/usr/bin"))]
#[case::agent_env_has_no_path(None, None)]
#[tokio::test]
async fn path_for_programs(#[case] agent_path: Option<&'static str>, #[case] want: Option<&str>) {
    let dir = command_folder("");
    let env: EnvLookup = Arc::new(move |k| if k == "PATH" { agent_path.map(String::from) } else { None });
    let decl = tool("t", ToolRunner::Command, json!({"command": ["sh", "-c", "printf %s \"$PATH\""]}));
    let t = FileTools::from_tools(&[decl], &dir, FileToolsOptions { allow_commands: true, env: Some(env) }).unwrap();
    let want = want.map_or_else(|| std::env::var("PATH").unwrap(), String::from);
    assert_eq!(t.call("t", Value::Null, &cx()).await.unwrap(), json!(want));
}

/// Whether process `pid` still runs (a zombie does not).
#[cfg(unix)]
fn running(pid: &str) -> bool {
    let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// A program still running when the call times out or is cancelled is killed. (The
/// timeout is generous: a new executable can take a while to start on macOS.)
#[cfg(unix)]
#[rstest]
#[case::tool_timeout(Some(Duration::from_secs(2)), false, HostError::Timeout)]
#[case::cancelled(None, true, HostError::Cancelled)]
#[tokio::test]
async fn command_is_killed(#[case] timeout: Option<Duration>, #[case] cancel: bool, #[case] want: HostError) {
    let dir = command_folder("echo $$ > pid; exec sleep 10");
    let t = tools(&[with_policy(tool("t", ToolRunner::Command, json!(["./bin/t"])), timeout, 0)], &dir);
    let c = cx();
    let pid_file = dir.join("pid");
    if cancel {
        // Once the program runs.
        let (token, pid_file) = (c.cancel.clone(), pid_file.clone());
        tokio::spawn(async move {
            eventually("the program to start", || pid_file.exists()).await;
            token.cancel();
        });
    }
    let t0 = Instant::now();
    assert_eq!(t.call("t", Value::Null, &c).await.unwrap_err(), want);
    assert!(t0.elapsed() < Duration::from_secs(5));
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
    eventually("the program to be killed", || !running(&pid)).await;
}

/// `retries` repeats a failing program: it succeeds on its third run.
#[cfg(unix)]
#[rstest]
#[case::enough_retries(2, Ok(json!({"run": 3})))]
#[case::too_few_retries(1, Err("run 2 failed"))]
#[case::none_by_default(0, Err("run 1 failed"))]
#[tokio::test]
async fn command_retries(#[case] retries: u32, #[case] want: Result<Value, &str>) {
    let dir = command_folder(
        r#"n=$(cat count 2>/dev/null || echo 0); n=$((n+1)); echo $n > count
if [ "$n" -lt 3 ]; then echo "run $n failed" >&2; exit 1; fi
echo "{\"run\": $n}""#,
    );
    let t = tools(&[with_policy(tool("t", ToolRunner::Command, json!(["./bin/t"])), None, retries)], &dir);
    match (t.call("t", Value::Null, &cx()).await, want) {
        (Ok(v), Ok(w)) => assert_eq!(v, w),
        (Err(HostError::Failed { message }), Err(text)) => assert!(message.contains(text), "{message}"),
        (got, want) => panic!("got {got:?}, want {want:?}"),
    }
}

#[tokio::test]
async fn unknown_tools_are_not_registered() {
    let t = tools(&[], &temp_dir("none"));
    let err = t.call("nope", Value::Null, &cx()).await.unwrap_err();
    assert_eq!(err, HostError::NotRegistered { what: "tool".into(), name: "nope".into() });
}

// ----- http --------------------------------------------------------------------------

#[derive(Default)]
struct Receiver {
    /// Statuses in order; the last one repeats. 200 echoes the request.
    script: VecDeque<u16>,
    seen: Vec<(Method, Option<String>, Value, HeaderMap)>,
}

type Shared = Arc<Mutex<Receiver>>;

async fn receive(State(r): State<Shared>, method: Method, uri: Uri, headers: HeaderMap, body: String) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let status = {
        let mut r = r.lock().unwrap();
        r.seen.push((method.clone(), uri.query().map(str::to_string), body.clone(), headers.clone()));
        if r.script.len() > 1 { r.script.pop_front().unwrap() } else { r.script[0] }
    };
    match status {
        200 => Json(json!({ "method": method.as_str(), "body": body, "token": header(&headers, "authorization") }))
            .into_response(),
        s => (StatusCode::from_u16(s).unwrap(), format!("status {s}")).into_response(),
    }
}

async fn receiver(script: Vec<u16>) -> (Shared, String) {
    let shared: Shared = Arc::new(Mutex::new(Receiver { script: script.into(), ..Default::default() }));
    let base = serve(Router::new().route("/t", any(receive)).with_state(shared.clone())).await;
    (shared, format!("{base}/t"))
}

#[tokio::test]
async fn http_tools_send_the_input() {
    let (seen, url) = receiver(vec![200]).await;
    let t = tools(
        &[
            tool("post", ToolRunner::Http, json!({"url": url, "headers": {"Authorization": "Bearer b"}})),
            tool("get", ToolRunner::Http, json!({"url": url, "method": "GET", "params": {"v": 2}})),
        ],
        &temp_dir("http"),
    );
    let c = cx();
    let out = t.call("post", json!({"invoice": "A-1"}), &c).await.unwrap();
    assert_eq!(out, json!({"method": "POST", "body": {"invoice": "A-1"}, "token": "Bearer b"}));
    t.call("get", json!({"q": "x"}), &c).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.seen[1].1.as_deref(), Some("v=2&q=x"));
    let headers = &seen.seen[0].3;
    assert_eq!(header(headers, "traceparent"), json!(TRACEPARENT));
    assert_eq!(header(headers, "x-agenz-run-id"), json!(c.run_id.to_string()));
    assert_eq!(header(headers, "x-agenz-step"), json!("lookup"));
}

/// Statuses the server answers with, the tool's `retries`, then how many requests were
/// made and the outcome (`Err` holds text of the error).
#[rstest]
#[case::retried_until_success(vec![503, 502, 200], 2, 3, Ok(()))]
#[case::rate_limit_retried(vec![429, 200], 1, 2, Ok(()))]
#[case::retries_exhausted(vec![503], 1, 2, Err("HTTP 503"))]
#[case::client_errors_are_final(vec![400], 3, 1, Err("HTTP 400"))]
#[case::no_retries_by_default(vec![500, 200], 0, 1, Err("status 500"))]
#[tokio::test]
async fn http_retries(
    #[case] script: Vec<u16>,
    #[case] retries: u32,
    #[case] requests: usize,
    #[case] want: Result<(), &str>,
) {
    let (seen, url) = receiver(script).await;
    let t = tools(&[with_policy(tool("t", ToolRunner::Http, json!(url)), None, retries)], &temp_dir("http"));
    match (t.call("t", json!({}), &cx()).await, want) {
        (Ok(_), Ok(())) => {}
        (Err(HostError::Failed { message }), Err(text)) => {
            assert!(message.contains(text) && message.contains("tool `t`"), "{message}")
        }
        (got, want) => panic!("got {got:?}, want {want:?}"),
    }
    assert_eq!(seen.lock().unwrap().seen.len(), requests);
}

// ----- mcp over HTTP -----------------------------------------------------------------

#[tokio::test]
async fn mcp_http_tools() {
    let log: Log = Arc::default();
    let base = serve(modern_app(log.clone())).await;
    let st: Legacy = Arc::default();
    let legacy = serve(legacy_app(st.clone())).await;
    let t = tools(
        &[
            tool("search_docs", ToolRunner::Mcp, json!({"server": format!("{base}/mcp"), "tool": "search"})),
            with_policy(
                tool("slow", ToolRunner::Mcp, json!({"server": format!("{legacy}/mcp"), "tool": "slow"})),
                Some(Duration::from_millis(300)),
                0,
            ),
        ],
        &temp_dir("mcp"),
    );
    let out = t.call("search_docs", json!({"query": "refunds"}), &cx()).await.unwrap();
    assert_eq!(out, json!({"hits": 1, "query": "refunds"}));
    let t0 = Instant::now();
    assert_eq!(t.call("slow", json!({}), &cx()).await.unwrap_err(), HostError::Timeout);
    assert!(t0.elapsed() < Duration::from_secs(3));
}

// ----- mcp over stdio ----------------------------------------------------------------

/// The Python interpreter's own path (not a shim, which may need more environment).
fn python() -> String {
    let out = std::process::Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("python3 is installed");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn fixture() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_stdio_server.py").to_string_lossy().into_owned()
}

/// Tools on one stdio server in `mode` (`timeout` on `slow`), and its log file.
fn stdio_tools(mode: &str, names: &[&str], timeout: Option<Duration>) -> (FileTools, PathBuf) {
    let dir = temp_dir("stdio");
    let log = dir.join("log.jsonl");
    let command = json!([python(), fixture(), mode, log.to_string_lossy()]);
    let decls: Vec<ToolDecl> = names
        .iter()
        .map(|n| {
            let config = json!({"command": command, "tool": n, "env": ["AGENZ_TEST_VAR"]});
            with_policy(tool(n, ToolRunner::Mcp, config), timeout.filter(|_| *n == "slow"), 0)
        })
        .collect();
    (tools(&decls, &dir), log)
}

/// Every message the server received.
fn received(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn methods(log: &Path) -> Vec<String> {
    received(log).iter().map(|m| m["method"].as_str().unwrap_or("(response)").to_string()).collect()
}

/// One process serves every tool naming the same command, in either protocol era.
#[rstest]
#[case::legacy("legacy", &["initialize", "notifications/initialized"])]
#[case::modern("modern", &["initialize"])]
#[tokio::test]
async fn mcp_stdio_tools(#[case] mode: &str, #[case] handshake: &[&str]) {
    let (t, log) = stdio_tools(mode, &["echo", "pid", "fail", "ghost"], None);
    let c = cx();

    // Arguments in, JSON text out; only listed variables reach the server.
    let out = t.call("echo", json!({"x": 1}), &c).await.unwrap();
    assert_eq!(out, json!({"echo": {"x": 1}, "env": {"AGENZ_TEST_VAR": "v", "HOME": null}}));
    // The same process each time.
    let pid = t.call("pid", Value::Null, &c).await.unwrap();
    assert_eq!(t.call("pid", Value::Null, &c).await.unwrap(), pid);
    // Tool errors and unknown tools fail.
    let HostError::Failed { message } = t.call("fail", json!({}), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("quota exceeded") && message.contains("tool `fail`"), "{message}");
    let HostError::Failed { message } = t.call("ghost", json!({}), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("Unknown tool"), "{message}");
    let HostError::Failed { message } = t.call("echo", json!([1]), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("must be an object"), "{message}");

    let m = methods(&log);
    assert_eq!(&m[..handshake.len()], handshake, "{m:?}");
    assert_eq!(m.iter().filter(|m| *m == "initialize").count(), 1, "{m:?}");
    // The server's ping was answered.
    assert!(received(&log).iter().any(|r| r["id"].as_str().is_some_and(|i| i.starts_with("srv-"))), "{m:?}");
    if mode == "modern" {
        let call = received(&log).into_iter().find(|r| r["method"] == json!("tools/call")).unwrap();
        assert_eq!(call["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"], json!("2026-07-28"));
    }
}

/// A server that exits fails the call with the end of its stderr; the next call starts
/// it again. Dropping the tools kills it.
#[tokio::test]
async fn mcp_stdio_restarts_after_exit() {
    let (t, log) = stdio_tools("legacy", &["pid", "exit"], None);
    let c = cx();
    let first = t.call("pid", Value::Null, &c).await.unwrap();
    let HostError::Failed { message } = t.call("exit", json!({}), &c).await.unwrap_err() else { panic!() };
    assert!(message.contains("exited") && message.contains("out of cheese"), "{message}");
    let second = t.call("pid", Value::Null, &c).await.unwrap();
    assert_ne!(first, second);
    assert_eq!(methods(&log).iter().filter(|m| *m == "initialize").count(), 2);

    // Dropping the tools kills the server.
    drop(t);
    #[cfg(unix)]
    eventually("the server to be killed", || !running(&second.to_string())).await;
}

/// An abandoned call is cancelled on the server.
#[rstest]
#[case::tool_timeout(Some(Duration::from_millis(300)), false, HostError::Timeout)]
#[case::cancelled(None, true, HostError::Cancelled)]
#[tokio::test]
async fn mcp_stdio_abandoned_calls(#[case] timeout: Option<Duration>, #[case] cancel: bool, #[case] want: HostError) {
    let (t, log) = stdio_tools("legacy", &["slow", "pid"], timeout);
    let c = cx();
    // Start the server first, so the timeout covers only the call.
    t.call("pid", Value::Null, &c).await.unwrap();
    if cancel {
        let token = c.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            token.cancel();
        });
    }
    let t0 = Instant::now();
    assert_eq!(t.call("slow", Value::Null, &c).await.unwrap_err(), want);
    assert!(t0.elapsed() < Duration::from_secs(3));
    eventually("notifications/cancelled", || methods(&log).iter().any(|m| m == "notifications/cancelled")).await;
    let note = received(&log).into_iter().find(|r| r["method"] == json!("notifications/cancelled")).unwrap();
    let call = received(&log).into_iter().rfind(|r| r["method"] == json!("tools/call")).unwrap();
    assert_eq!(note["params"]["requestId"], call["id"]);
}
