//! [`HttpHumans`]: the built-in `http` channel for people declared under `humans:`.
//!
//! Its config is `url` plus optional extras named like the keyword arguments of
//! Python's `requests` ([`HTTP_OPTIONS`]): `method` (default POST), `params`, `headers`,
//! `cookies`, `auth`, `timeout` (one attempt, default 5m), `allow_redirects`, `verify`,
//! `cert`, `proxies`, and `retry`. The `AskRequest` is the JSON body, and the step
//! waits for the answer in the response: `{"answer": <value>}`. Delivery is retried on a timed-out attempt,
//! 408, 429, 5xx and connection errors, with the same `Idempotency-Key` each time so the
//! receiver can tell a retry from a new question. Any other status, or a success
//! without an `answer`, fails the step. The wait never runs past the ask's own
//! `timeout`; when it passes, or every attempt timed out, the ask has timed out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{AskRequest, Backoff, Dur, HostError, HumanDecl, RetryPolicy, Value};
use agenz_ports::{Cx, HumanChannel, HumanReply, async_trait};
use reqwest::header::{CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode, Url};

use crate::http::{excerpt, guarded, header_map, parse_url, request_headers, transport_error};

/// The header carrying `<run_id>/<ask key>`: the same on every attempt of one ask.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";

/// Default time for one delivery attempt.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(300);
/// Default retries after a failed attempt.
pub const HTTP_RETRY: RetryPolicy = RetryPolicy { attempts: 3, backoff: Backoff::Exponential };

/// What `humans.<name>.http` takes besides `url`: the keyword arguments of Python's
/// `requests` that apply to posting a question, plus `retry`.
pub const HTTP_OPTIONS: &[&str] = &[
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
    "retry",
];

/// `requests` arguments that do not apply: the body is always the question.
const BODY_OPTIONS: &[&str] = &["data", "json", "files"];

/// One person's `http` channel, ready to use.
struct Target {
    /// Its own client when the config sets connection options (`allow_redirects`,
    /// `verify`, `cert`, `proxies`, a connect timeout); else the shared one.
    client: Option<reqwest::Client>,
    /// With `params` appended.
    url: Url,
    method: Method,
    headers: HeaderMap,
    auth: Option<(String, Option<String>)>,
    timeout: Duration,
    retry: RetryPolicy,
}

/// The built-in `http` [`HumanChannel`]: POST the question to `url`, wait for the
/// answer.
pub struct HttpHumans {
    http: reqwest::Client,
    /// Prepared targets by config, so a per-person client is built once.
    targets: Mutex<HashMap<String, Arc<Target>>>,
}

impl std::fmt::Debug for HttpHumans {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpHumans").finish_non_exhaustive()
    }
}

/// One attempt's failure: worth another attempt, or final.
enum Failure {
    Retry(HostError),
    Final(HostError),
}

/// A scalar config value as text (`params` values may be numbers or booleans).
fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn string_map(v: &Value, what: &str, errors: &mut Vec<String>) -> Vec<(String, String)> {
    let Value::Object(o) = v else {
        errors.push(format!("`{what}` must be a mapping"));
        return vec![];
    };
    let mut out = vec![];
    for (k, v) in o {
        match scalar(v) {
            Some(s) => out.push((k.clone(), s)),
            None => errors.push(format!("`{what}.{k}` must be a string, number or boolean")),
        }
    }
    out
}

/// `timeout`: seconds, a duration like `30s`, or `[connect, read]` (as in `requests`).
fn duration(v: &Value) -> Result<Duration, String> {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(secs) if secs > 0.0 && secs.is_finite() => Ok(Duration::from_secs_f64(secs)),
            _ => Err(format!("`{n}` is not a positive number of seconds")),
        },
        Value::String(s) => Dur::parse(s).map(|d| d.duration()),
        _ => Err("expected seconds or a duration like `30s`".into()),
    }
}

fn retry(v: &Value, errors: &mut Vec<String>) -> RetryPolicy {
    let mut r = HTTP_RETRY;
    let Value::Object(o) = v else {
        errors.push("`retry` must be a mapping like `{ attempts: 3, backoff: exponential }`".into());
        return r;
    };
    for (k, v) in o {
        match (k.as_str(), v) {
            ("attempts", Value::Number(n)) if n.as_u64().is_some_and(|n| n <= u32::MAX as u64) => {
                r.attempts = n.as_u64().unwrap_or_default() as u32;
            }
            ("attempts", _) => errors.push("`retry.attempts` must be a non-negative integer".into()),
            ("backoff", Value::String(b)) if b == "fixed" => r.backoff = Backoff::Fixed,
            ("backoff", Value::String(b)) if b == "exponential" => r.backoff = Backoff::Exponential,
            ("backoff", _) => errors.push("`retry.backoff` must be `fixed` or `exponential`".into()),
            (other, _) => errors.push(format!("`retry` does not take `{other}` (it takes attempts, backoff)")),
        }
    }
    r
}

fn read_file(path: &str, what: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("`{what}`: cannot read `{path}`: {e}"))
}

/// Read a person's `http` config: every problem, joined by `; `.
fn target(person: &HumanDecl) -> Result<Target, String> {
    let fail = |e: String| format!("humans.{}.http: {e}", person.name);
    let config = match person.channel.as_ref() {
        Some(c) if c.kind == "http" => &c.config,
        _ => return Err(format!("`{}` has no `http` channel", person.name)),
    };
    let short;
    let o = match config {
        Value::Object(o) => o,
        // `http: <url>`
        Value::String(u) => {
            short = [("url".to_string(), Value::String(u.clone()))].into_iter().collect();
            &short
        }
        _ => return Err(fail("expected a URL, or a mapping of request options with a `url`".into())),
    };
    let mut errors = vec![];
    for k in o.keys().filter(|k| k.as_str() != "url" && !HTTP_OPTIONS.contains(&k.as_str())) {
        if BODY_OPTIONS.contains(&k.as_str()) {
            errors.push(format!("`{k}` is not taken: the request body is always the question"));
        } else {
            errors.push(format!("unknown option `{k}` (besides `url` it takes {})", HTTP_OPTIONS.join(", ")));
        }
    }
    let url = match o.get("url") {
        Some(Value::String(u)) => parse_url(u).map_err(|e| errors.push(e)).ok(),
        Some(_) => {
            errors.push("`url` must be a string".into());
            None
        }
        None => {
            errors.push("`url` is required".into());
            None
        }
    };
    let method = match o.get("method") {
        None => Method::POST,
        Some(Value::String(m)) => Method::from_bytes(m.trim().to_ascii_uppercase().as_bytes()).unwrap_or_else(|_| {
            errors.push(format!("`{m}` is not an HTTP method"));
            Method::POST
        }),
        Some(_) => {
            errors.push("`method` must be a string".into());
            Method::POST
        }
    };
    let mut pairs: Vec<(String, String)> = match o.get("headers") {
        None => vec![],
        Some(v) => string_map(v, "headers", &mut errors),
    };
    if let Some(v) = o.get("cookies") {
        let cookies = string_map(v, "cookies", &mut errors);
        if !cookies.is_empty() {
            let line = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
            pairs.push((COOKIE.as_str().to_string(), line));
        }
    }
    let headers = header_map(&pairs.into_iter().collect()).unwrap_or_else(|e| {
        errors.push(e);
        HeaderMap::new()
    });
    let params = o.get("params").map(|v| string_map(v, "params", &mut errors)).unwrap_or_default();
    let auth = match o.get("auth") {
        None => None,
        Some(Value::Array(a)) => match a.as_slice() {
            [Value::String(u)] => Some((u.clone(), None)),
            [Value::String(u), Value::String(p)] => Some((u.clone(), Some(p.clone()))),
            _ => {
                errors.push("`auth` must be `[user, password]`".into());
                None
            }
        },
        Some(_) => {
            errors.push("`auth` must be `[user, password]` (other schemes go in `headers`)".into());
            None
        }
    };
    let (timeout, connect) = match o.get("timeout") {
        None => (HTTP_TIMEOUT, None),
        Some(Value::Array(a)) if a.len() == 2 => match (duration(&a[0]), duration(&a[1])) {
            (Ok(c), Ok(r)) => (c + r, Some(c)),
            (Err(e), _) | (_, Err(e)) => {
                errors.push(format!("`timeout`: {e}"));
                (HTTP_TIMEOUT, None)
            }
        },
        Some(v) => match duration(v) {
            Ok(t) => (t, None),
            Err(e) => {
                errors.push(format!("`timeout`: {e} (or `[connect, read]`)"));
                (HTTP_TIMEOUT, None)
            }
        },
    };
    let retry = o.get("retry").map(|v| retry(v, &mut errors)).unwrap_or(HTTP_RETRY);

    // Connection options: a client of its own.
    let mut builder = reqwest::Client::builder().user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")));
    let mut own = false;
    if let Some(c) = connect {
        builder = builder.connect_timeout(c);
        own = true;
    }
    match o.get("allow_redirects") {
        None | Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            builder = builder.redirect(reqwest::redirect::Policy::none());
            own = true;
        }
        Some(_) => errors.push("`allow_redirects` must be true or false".into()),
    }
    match o.get("verify") {
        None | Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            builder = builder.tls_danger_accept_invalid_certs(true);
            own = true;
        }
        Some(Value::String(path)) => {
            match read_file(path, "verify").and_then(|pem| {
                reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| format!("`verify`: `{path}`: {e}"))
            }) {
                Ok(certs) => {
                    for c in certs {
                        builder = builder.add_root_certificate(c);
                    }
                    own = true;
                }
                Err(e) => errors.push(e),
            }
        }
        Some(_) => errors.push("`verify` must be true, false or the path of a CA bundle".into()),
    }
    if let Some(v) = o.get("cert") {
        let pem = match v {
            Value::String(path) => read_file(path, "cert"),
            Value::Array(a) => match a.as_slice() {
                // A certificate and its key: one PEM for the identity.
                [Value::String(cert), Value::String(key)] => read_file(cert, "cert").and_then(|mut pem| {
                    pem.push(b'\n');
                    pem.extend(read_file(key, "cert")?);
                    Ok(pem)
                }),
                _ => Err("`cert` must be a path, or `[cert, key]` paths".into()),
            },
            _ => Err("`cert` must be a path, or `[cert, key]` paths".into()),
        };
        match pem.and_then(|p| reqwest::Identity::from_pem(&p).map_err(|e| format!("`cert`: {e}"))) {
            Ok(id) => {
                builder = builder.identity(id);
                own = true;
            }
            Err(e) => errors.push(e),
        }
    }
    if let Some(v) = o.get("proxies") {
        for (scheme, proxy) in string_map(v, "proxies", &mut errors) {
            let p = match scheme.as_str() {
                "http" => reqwest::Proxy::http(&proxy),
                "https" => reqwest::Proxy::https(&proxy),
                "all" => reqwest::Proxy::all(&proxy),
                other => {
                    errors.push(format!("`proxies.{other}`: the keys are http, https and all"));
                    continue;
                }
            };
            match p {
                Ok(p) => {
                    builder = builder.proxy(p);
                    own = true;
                }
                Err(e) => errors.push(format!("`proxies.{scheme}`: {e}")),
            }
        }
    }
    let client = if own {
        match builder.build() {
            Ok(c) => Some(c),
            Err(e) => {
                errors.push(format!("could not build the HTTP client: {e}"));
                None
            }
        }
    } else {
        None
    };
    match url {
        Some(mut url) if errors.is_empty() => {
            if !params.is_empty() {
                url.query_pairs_mut().extend_pairs(&params);
            }
            Ok(Target { client, url, method, headers, auth, timeout, retry })
        }
        _ => Err(fail(errors.join("; "))),
    }
}

impl HttpHumans {
    pub fn new() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("could not build the HTTP client: {e}"))?;
        Ok(HttpHumans { http, targets: Mutex::new(HashMap::new()) })
    }

    /// The prepared target for `person`, built once per config.
    fn target(&self, person: &HumanDecl) -> Result<Arc<Target>, String> {
        let key = format!(
            "{}\u{0}{}",
            person.name,
            person.channel.as_ref().map(|c| c.config.to_string()).unwrap_or_default()
        );
        if let Some(t) = self.targets.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(t.clone());
        }
        let t = Arc::new(target(person)?);
        self.targets.lock().unwrap_or_else(|e| e.into_inner()).insert(key, t.clone());
        Ok(t)
    }

    async fn attempt(&self, ch: &Target, what: &str, request: &AskRequest, cx: &Cx) -> Result<Value, Failure> {
        let mut headers = request_headers(&ch.headers, cx, "application/json");
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Ok(v) = HeaderValue::from_str(&format!("{}/{}", request.run_id, request.key)) {
            headers.insert(HeaderName::from_static(IDEMPOTENCY_HEADER), v);
        }
        let client = ch.client.as_ref().unwrap_or(&self.http);
        let mut req = client.request(ch.method.clone(), ch.url.clone()).headers(headers);
        if let Some((user, password)) = &ch.auth {
            req = req.basic_auth(user, password.as_ref());
        }
        let sent = req.json(request).send();
        let resp = match guarded(cx, Some(ch.timeout), async { sent.await.map_err(|e| transport_error(what, e)) }).await
        {
            Ok(r) => r,
            Err(HostError::Cancelled) => return Err(Failure::Final(HostError::Cancelled)),
            // Timeouts and connection errors are worth another attempt.
            Err(e) => return Err(Failure::Retry(e)),
        };
        let status = resp.status();
        let body = match guarded(cx, Some(ch.timeout), async {
            resp.bytes().await.map(|b| b.to_vec()).map_err(|e| transport_error(what, e))
        })
        .await
        {
            Ok(b) => b,
            Err(HostError::Cancelled) => return Err(Failure::Final(HostError::Cancelled)),
            Err(e) => return Err(Failure::Retry(e)),
        };
        if !status.is_success() {
            let e = status_failure(what, status, &body);
            let again = status == StatusCode::REQUEST_TIMEOUT
                || status == StatusCode::TOO_MANY_REQUESTS
                || status.is_server_error();
            return Err(if again { Failure::Retry(e) } else { Failure::Final(e) });
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(Value::Object(mut o)) if o.contains_key("answer") => Ok(o.remove("answer").unwrap_or(Value::Null)),
            _ => Err(Failure::Final(HostError::failed(format!(
                "{what}: the response must be JSON `{{\"answer\": ...}}`, got `{}`",
                excerpt(&body)
            )))),
        }
    }
}

fn status_failure(what: &str, status: StatusCode, body: &[u8]) -> HostError {
    let ex = excerpt(body);
    if ex.is_empty() {
        HostError::failed(format!("{what}: HTTP {status}"))
    } else {
        HostError::failed(format!("{what}: HTTP {status}: {ex}"))
    }
}

/// The pause before retry number `n` (0-based).
pub(crate) fn backoff(b: Backoff, n: u32) -> Duration {
    match b {
        Backoff::Fixed => Duration::from_millis(500),
        Backoff::Exponential => Duration::from_millis(500u64.saturating_mul(1 << n.min(6))),
    }
}

#[async_trait]
impl HumanChannel for HttpHumans {
    fn kind(&self) -> &str {
        "http"
    }

    fn check(&self, person: &HumanDecl) -> Result<(), String> {
        self.target(person).map(|_| ())
    }

    async fn ask(&self, person: &HumanDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        let ch = self.target(person).map_err(HostError::failed)?;
        let what = format!("asking `{}`", request.to);
        let mut n = 0;
        loop {
            tracing::debug!(to = %request.to, ask = %request.key, attempt = n + 1, "posting the question");
            match self.attempt(&ch, &what, request, cx).await {
                Ok(answer) => return Ok(HumanReply::Answer(answer)),
                Err(Failure::Final(e)) => return Err(e),
                Err(Failure::Retry(e)) => {
                    let pause = backoff(ch.retry.backoff, n);
                    let out_of_time = cx.remaining().is_some_and(|left| left <= pause);
                    if n >= ch.retry.attempts || out_of_time {
                        return Err(e);
                    }
                    tracing::warn!(to = %request.to, ask = %request.key, error = %e, "asking failed; retrying");
                    tokio::select! {
                        _ = cx.cancel.cancelled() => return Err(HostError::Cancelled),
                        _ = tokio::time::sleep(pause) => {}
                    }
                    n += 1;
                }
            }
        }
    }
}
