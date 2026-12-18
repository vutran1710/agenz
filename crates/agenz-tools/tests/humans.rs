//! Asking people over HTTP: POST the question; the response answers, or the receiver
//! answers later through `resume`; delivery is retried when it fails.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_model::{AskRequest, Channel, HostError, PersonDecl, RunId, StepId, Value, json};
use agenz_ports::{Cx, HumanChannel, HumanReply};
use agenz_tools::{HTTP_OPTIONS, HttpChannel, PauseChannel, REQUEST_OPTIONS};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rstest::rstest;

/// What the receiving end does with one request.
#[derive(Clone, Debug)]
enum Reply {
    Answer(Value),
    Status(u16),
    /// 200 with a body that carries no `answer`: the receiver took the question.
    Accepted,
    /// 202 without a body.
    Empty,
    /// Hold the request longer than any attempt may take.
    Hang,
}

#[derive(Default)]
struct Receiver {
    /// Replies in order; the last one repeats.
    script: VecDeque<Reply>,
    seen: Vec<(Value, HeaderMap)>,
    /// Method and query string of each request.
    lines: Vec<(Method, Option<String>)>,
}

type Shared = Arc<Mutex<Receiver>>;

async fn receive(
    State(r): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let reply = {
        let mut r = r.lock().unwrap();
        r.seen.push((body, headers));
        r.lines.push((method, uri.query().map(str::to_string)));
        if r.script.len() > 1 { r.script.pop_front().unwrap() } else { r.script[0].clone() }
    };
    match reply {
        Reply::Answer(v) => Json(json!({ "answer": v })).into_response(),
        Reply::Status(s) => StatusCode::from_u16(s).unwrap().into_response(),
        Reply::Accepted => Json(json!({ "queued": true })).into_response(),
        Reply::Empty => StatusCode::ACCEPTED.into_response(),
        Reply::Hang => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            StatusCode::OK.into_response()
        }
    }
}

/// A receiver answering with `script`, and its URL.
async fn receiver(script: Vec<Reply>) -> (Shared, String) {
    let shared: Shared = Arc::new(Mutex::new(Receiver { script: script.into(), ..Default::default() }));
    let app = Router::new()
        .route("/asks", any(receive))
        .route("/moved", any(|| async { (StatusCode::TEMPORARY_REDIRECT, [("location", "/asks")]) }))
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (shared, format!("http://{addr}/asks"))
}

/// A person whose `http` channel has `config`.
fn person(name: &str, config: Value) -> PersonDecl {
    PersonDecl {
        name: name.into(),
        channel: Channel { kind: "http".into(), config_src: config.clone(), config },
        implicit: false,
    }
}

/// `admin` reached at `url`, with a fixed backoff and an `X-Token` header.
fn human(url: &str, attempts: u32, timeout_ms: u64) -> PersonDecl {
    person(
        "admin",
        json!({
            "url": url,
            "headers": { "X-Token": "t" },
            "timeout": format!("{timeout_ms}ms"),
            "retry": { "attempts": attempts, "backoff": "fixed" },
        }),
    )
}

async fn put(who: &PersonDecl, c: &Cx) -> Result<HumanReply, HostError> {
    let h = HttpChannel::new().unwrap();
    h.check(who).unwrap();
    h.ask(who, &ask(c.run_id), c).await
}

fn ask(run_id: RunId) -> AskRequest {
    common::ask("admin", run_id)
}

fn cx() -> Cx {
    Cx::new(RunId::new(), StepId::new("decide"))
}

fn header(h: &HeaderMap, name: &str) -> Value {
    h.get(name).and_then(|v| v.to_str().ok()).map_or(Value::Null, |s| json!(s))
}

#[tokio::test]
async fn posts_the_question_and_returns_the_answer() {
    let (seen, url) = receiver(vec![Reply::Answer(json!("Approve"))]).await;
    let c = cx();
    let req = ask(c.run_id);
    assert_eq!(put(&human(&url, 3, 2000), &c).await.unwrap(), HumanReply::Answer(json!("Approve")));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.seen.len(), 1);
    assert_eq!(seen.lines[0], (Method::POST, None));
    let (body, headers) = &seen.seen[0];
    assert_eq!(body, &serde_json::to_value(&req).unwrap());
    assert_eq!(header(headers, "x-token"), json!("t"));
    assert_eq!(header(headers, "content-type"), json!("application/json"));
    assert_eq!(header(headers, "x-agenz-run-id"), json!(c.run_id.to_string()));
    assert_eq!(header(headers, "idempotency-key"), json!(format!("{}/decide", c.run_id)));
}

/// Any other 2xx: the receiver took the question and answers later through `resume`.
#[rstest]
#[case::json_without_answer(Reply::Accepted)]
#[case::no_body(Reply::Empty)]
#[tokio::test]
async fn other_successes_defer(#[case] reply: Reply) {
    let (seen, url) = receiver(vec![reply]).await;
    assert_eq!(put(&human(&url, 3, 2000), &cx()).await.unwrap(), HumanReply::Defer);
    assert_eq!(seen.lock().unwrap().seen.len(), 1);
}

#[tokio::test]
async fn pause_always_defers() {
    let c = cx();
    let who = person("anyone", Value::Null);
    assert_eq!(PauseChannel.ask(&who, &ask(c.run_id), &c).await.unwrap(), HumanReply::Defer);
    assert_eq!(PauseChannel.kind(), "pause");
    assert!(PauseChannel.check(&who).is_ok());
}

/// Failed deliveries are retried, with the same idempotency key, until one is answered.
#[rstest]
#[case::server_error(vec![Reply::Status(503), Reply::Status(500), Reply::Answer(json!("Reject"))], 3)]
#[case::rate_limited(vec![Reply::Status(429), Reply::Answer(json!("Reject"))], 2)]
#[case::request_timeout(vec![Reply::Status(408), Reply::Answer(json!("Reject"))], 2)]
#[case::attempt_timed_out(vec![Reply::Hang, Reply::Answer(json!("Reject"))], 2)]
#[tokio::test]
async fn retries_until_answered(#[case] script: Vec<Reply>, #[case] posts: usize) {
    let (seen, url) = receiver(script).await;
    let who = human(&url, 3, 300);
    let c = cx();
    assert_eq!(put(&who, &c).await.unwrap(), HumanReply::Answer(json!("Reject")));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.seen.len(), posts);
    let keys: Vec<Value> = seen.seen.iter().map(|(_, h)| header(h, "idempotency-key")).collect();
    assert!(keys.iter().all(|k| *k == keys[0]), "{keys:?}");
}

/// When asking fails for good: how many POSTs were made, and the error.
#[rstest]
#[case::retries_exhausted(Reply::Status(503), 3, "HTTP 503")]
#[case::client_error_is_not_retried(Reply::Status(400), 1, "HTTP 400")]
#[case::unauthorized_is_not_retried(Reply::Status(401), 1, "HTTP 401")]
#[case::every_attempt_timed_out(Reply::Hang, 3, "timed out")]
#[tokio::test]
async fn gives_up(#[case] reply: Reply, #[case] posts: usize, #[case] error: &str) {
    let (seen, url) = receiver(vec![reply]).await;
    let who = human(&url, 2, 300);
    let c = cx();
    let err = put(&who, &c).await.unwrap_err();
    assert!(err.to_string().contains(error), "{err}");
    assert_eq!(seen.lock().unwrap().seen.len(), posts);
}

#[tokio::test]
async fn every_attempt_timing_out_is_a_timeout() {
    let (_, url) = receiver(vec![Reply::Hang]).await;
    let who = human(&url, 1, 200);
    let c = cx();
    assert_eq!(put(&who, &c).await.unwrap_err(), HostError::Timeout);
}

/// The ask's own deadline bounds the whole wait, retries included.
#[tokio::test]
async fn the_ask_deadline_stops_retries() {
    let (seen, url) = receiver(vec![Reply::Hang]).await;
    let who = human(&url, 10, 5000);
    let mut c = cx();
    c.deadline = Some(Instant::now() + Duration::from_millis(400));
    let t0 = Instant::now();
    assert_eq!(put(&who, &c).await.unwrap_err(), HostError::Timeout);
    assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    assert_eq!(seen.lock().unwrap().seen.len(), 1);
}

#[tokio::test]
async fn cancellation_stops_the_wait() {
    let (_, url) = receiver(vec![Reply::Hang]).await;
    let who = human(&url, 3, 5000);
    let c = cx();
    let cancel = c.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let t0 = Instant::now();
    assert_eq!(put(&who, &c).await.unwrap_err(), HostError::Cancelled);
    assert!(t0.elapsed() < Duration::from_secs(2));
}

/// The extras in the config reach the request.
#[rstest]
#[case::method_and_params(
    json!({"method": "put", "params": {"team": "ops", "n": 2}}),
    Method::PUT,
    Some("n=2&team=ops"),
    &[]
)]
#[case::params_join_the_url_query(json!({"params": {"b": true}}), Method::POST, Some("a=1&b=true"), &[])]
#[case::auth(json!({"auth": ["ops", "pw"]}), Method::POST, None, &[("authorization", "Basic b3BzOnB3")])]
#[case::cookies(json!({"cookies": {"sid": "s1", "lang": "en"}}), Method::POST, None, &[("cookie", "lang=en; sid=s1")])]
#[case::bearer_token_in_headers(
    json!({"headers": {"Authorization": "Bearer tok"}}),
    Method::POST,
    None,
    &[("authorization", "Bearer tok")]
)]
#[case::proxies_for_other_schemes_only(json!({"proxies": {"https": "http://127.0.0.1:9"}}), Method::POST, None, &[])]
#[tokio::test]
async fn extras_are_used(
    #[case] extras: Value,
    #[case] method: Method,
    #[case] query: Option<&str>,
    #[case] headers: &[(&str, &str)],
) {
    let (seen, url) = receiver(vec![Reply::Answer(json!("Approve"))]).await;
    let url = if extras["params"]["b"] == json!(true) { format!("{url}?a=1") } else { url };
    let mut config = json!({ "url": url });
    config.as_object_mut().unwrap().extend(extras.as_object().unwrap().clone());
    let c = cx();
    assert_eq!(put(&person("admin", config), &c).await.unwrap(), HumanReply::Answer(json!("Approve")));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.lines[0], (method, query.map(str::to_string)));
    for (name, value) in headers {
        assert_eq!(header(&seen.seen[0].1, name), json!(value), "{name}");
    }
}

#[tokio::test]
async fn a_bare_url_is_enough() {
    let (seen, url) = receiver(vec![Reply::Answer(json!("Approve"))]).await;
    let c = cx();
    assert_eq!(put(&person("admin", json!(url)), &c).await.unwrap(), HumanReply::Answer(json!("Approve")));
    assert_eq!(seen.lock().unwrap().lines[0], (Method::POST, None));
}

/// `allow_redirects: false` stops at the redirect, as in `requests`.
#[rstest]
#[case::followed(json!({}), Ok(HumanReply::Answer(json!("Approve"))))]
#[case::not_followed(json!({"allow_redirects": false}), Err("HTTP 307".to_string()))]
#[tokio::test]
async fn redirects(#[case] extras: Value, #[case] want: Result<HumanReply, String>) {
    let (_, url) = receiver(vec![Reply::Answer(json!("Approve"))]).await;
    let mut config = json!({ "url": url.replace("/asks", "/moved"), "retry": {"attempts": 0} });
    config.as_object_mut().unwrap().extend(extras.as_object().unwrap().clone());
    let got = put(&person("admin", config), &cx()).await.map_err(|e| e.to_string());
    match (got, want) {
        (Ok(g), Ok(w)) => assert_eq!(g, w),
        (Err(g), Err(w)) => assert!(g.contains(&w), "{g}"),
        (g, w) => panic!("got {g:?}, want {w:?}"),
    }
}

/// Accepted forms of the extras: `timeout` as in `requests` (seconds, or
/// `[connect, read]`) or as a duration.
#[rstest]
#[case::timeout_seconds(json!({"timeout": 30}))]
#[case::timeout_fraction(json!({"timeout": 0.5}))]
#[case::timeout_duration(json!({"timeout": "30s"}))]
#[case::timeout_connect_read(json!({"timeout": [3.05, 27]}))]
#[case::verify_off(json!({"verify": false}))]
#[case::auth_user_only(json!({"auth": ["ops"]}))]
#[case::retry(json!({"retry": {"attempts": 0, "backoff": "exponential"}}))]
fn valid_extras(#[case] extras: Value) {
    let mut config = json!({ "url": "https://x.example/asks" });
    config.as_object_mut().unwrap().extend(extras.as_object().unwrap().clone());
    HttpChannel::new().unwrap().check(&person("admin", config)).unwrap();
}

/// The channel checks the extras when the agent is built and reports every problem.
#[rstest]
#[case::not_a_mapping(json!(3), "expected a URL, or a mapping")]
#[case::missing_url(json!({"method": "POST"}), "`url` is required")]
#[case::bad_url(json!({"url": "not a url"}), "invalid url")]
#[case::bad_scheme(json!({"url": "ftp://x/asks"}), "ftp")]
#[case::unknown_option(json!({"url": "http://x/asks", "heders": {}}), "unknown option `heders`")]
#[case::body_option(json!({"url": "http://x/asks", "json": {}}), "`json` is not taken: the request body is always the input")]
#[case::bad_method(json!({"url": "http://x/asks", "method": "PO ST"}), "not an HTTP method")]
#[case::bad_header_name(json!({"url": "http://x/asks", "headers": {"bad header": "v"}}), "bad header")]
#[case::nested_header_value(json!({"url": "http://x/asks", "headers": {"a": {"b": 1}}}), "`headers.a`")]
#[case::nested_param(json!({"url": "http://x/asks", "params": {"a": [1]}}), "`params.a`")]
#[case::bad_timeout(json!({"url": "http://x/asks", "timeout": "soon"}), "`timeout`")]
#[case::zero_timeout(json!({"url": "http://x/asks", "timeout": 0}), "positive number of seconds")]
#[case::bad_backoff(json!({"url": "http://x/asks", "retry": {"backoff": "linear"}}), "`retry.backoff`")]
#[case::unknown_retry_key(json!({"url": "http://x/asks", "retry": {"tries": 2}}), "`retry` does not take `tries`")]
#[case::auth_as_mapping(json!({"url": "http://x/asks", "auth": {"user": "x"}}), "`auth` must be `[user, password]`")]
#[case::redirects_not_bool(json!({"url": "http://x/asks", "allow_redirects": "no"}), "`allow_redirects`")]
#[case::missing_ca_bundle(json!({"url": "http://x/asks", "verify": "/no/such/ca.pem"}), "`verify`: cannot read")]
#[case::missing_client_cert(json!({"url": "http://x/asks", "cert": "/no/such/client.pem"}), "`cert`: cannot read")]
#[case::bad_proxy_scheme(json!({"url": "http://x/asks", "proxies": {"ftp": "http://p:1"}}), "`proxies.ftp`")]
#[case::every_problem(json!({"timeout": "soon", "nope": 1}), "unknown option `nope`")]
fn invalid_extras_are_reported(#[case] config: Value, #[case] needle: &str) {
    let err = HttpChannel::new().unwrap().check(&person("admin", config)).unwrap_err();
    // Reported at `ask.admin.http` by the caller: the message does not say where.
    assert!(!err.contains("admin"), "{err}");
    assert!(err.contains(needle), "{err}");
}

/// A person on another channel is not the `http` channel's.
#[test]
fn other_kinds_are_refused() {
    let mut p = person("admin", json!("http://x/asks"));
    p.channel.kind = "slack".into();
    let err = HttpChannel::new().unwrap().check(&p).unwrap_err();
    assert!(err.contains("slack"), "{err}");
}

#[test]
fn the_extras_are_the_documented_ones() {
    let mut request_and_retry = REQUEST_OPTIONS.to_vec();
    request_and_retry.push("retry");
    assert_eq!(HTTP_OPTIONS, request_and_retry.as_slice());
    assert_eq!(
        HTTP_OPTIONS,
        [
            "method",
            "params",
            "headers",
            "cookies",
            "auth",
            "timeout",
            "allow_redirects",
            "verify",
            "cert",
            "proxies",
            "retry"
        ]
    );
}
