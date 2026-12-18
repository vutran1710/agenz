//! Built-in channels to people: [`HttpChannel`] (`ask.<name>.http`) and
//! [`PauseChannel`] (`ask.<name>: pause`).
//!
//! The `http` config is `url` plus optional extras named like the keyword arguments of
//! Python's `requests` ([`HTTP_OPTIONS`]): `method` (default POST), `params`, `headers`,
//! `cookies`, `auth`, `timeout` (one attempt, default 5m), `allow_redirects`, `verify`,
//! `cert`, `proxies`, and `retry`. The `AskRequest` is the JSON body.
//!
//! A 2xx response with `{"answer": <value>}` answers at once. Any other 2xx means the
//! receiver took the question: the reply is [`HumanReply::Defer`], the run pauses, and
//! the receiver answers later through `resume`. Delivery is retried on a timed-out
//! attempt, 408, 429, 5xx and connection errors, with the same `Idempotency-Key:
//! <run_id>/<ask key>` each time so the receiver can tell a retry from a new question.
//! Any other status fails the step. The wait never runs past the ask's own deadline
//! (`cx.deadline`); when it passes, or every attempt timed out, the ask has timed out.
//!
//! A `say:` step POSTs `{"type": "say", ...}` (a [`SayRequest`]) the same way, with
//! `Idempotency-Key: <run_id>/<say key>`; any 2xx delivers it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{AskRequest, Backoff, HostError, PersonDecl, RetryPolicy, SayRequest, Value, channel_kind};
use agenz_ports::{Cx, HumanChannel, HumanReply, async_trait};
use reqwest::StatusCode;
use reqwest::header::{HeaderName, HeaderValue};

use crate::http::{excerpt, guarded, status_error, transport_error};
use crate::request::{self, Request, retryable_status};
use crate::retry::{Failure, backoff};

/// The header carrying `<run_id>/<ask key>`: the same on every attempt of one ask.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";

/// Default time for one delivery attempt.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(300);
/// Default retries after a failed attempt.
pub const HTTP_RETRY: RetryPolicy = RetryPolicy { attempts: 3, backoff: Backoff::Exponential };

/// What `ask.<name>.http` takes besides `url`: the keyword arguments of Python's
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

/// One person's `http` channel, ready to use.
#[derive(Debug)]
struct Target {
    request: Request,
    timeout: Duration,
    retry: RetryPolicy,
}

/// The built-in `http` [`HumanChannel`]: POST the question to `url`; the response
/// answers, or the receiver answers later through `resume`.
pub struct HttpChannel {
    http: reqwest::Client,
    /// Prepared targets by person and config, so a per-person client is built once.
    targets: Mutex<HashMap<String, Arc<Target>>>,
}

impl std::fmt::Debug for HttpChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpChannel").finish_non_exhaustive()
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

/// Read an `http` channel config: every problem, joined by `; `.
fn target(config: &Value) -> Result<Target, String> {
    let o = request::options(config)?;
    let mut errors = vec![];
    let request = Request::parse(&o, &["retry"], &mut errors);
    let retry = o.get("retry").map(|v| retry(v, &mut errors)).unwrap_or(HTTP_RETRY);
    match request {
        Some(request) if errors.is_empty() => {
            let timeout = request.timeout.unwrap_or(HTTP_TIMEOUT);
            Ok(Target { request, timeout, retry })
        }
        _ => Err(errors.join("; ")),
    }
}

/// The `http` config of `person`.
fn http_config(person: &PersonDecl) -> Result<&Value, String> {
    if person.channel.kind != channel_kind::HTTP {
        return Err(format!("`{}` is not asked over http (its channel is `{}`)", person.name, person.channel.kind));
    }
    Ok(&person.channel.config)
}

impl HttpChannel {
    pub fn new() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("could not build the HTTP client: {e}"))?;
        Ok(HttpChannel { http, targets: Mutex::new(HashMap::new()) })
    }

    /// The prepared target for `person`, built once per config.
    fn target(&self, person: &PersonDecl) -> Result<Arc<Target>, String> {
        let config = http_config(person)?;
        let key = format!("{}\u{0}{config}", person.name);
        if let Some(t) = self.targets.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(t.clone());
        }
        let t = Arc::new(target(config)?);
        self.targets.lock().unwrap_or_else(|e| e.into_inner()).insert(key, t.clone());
        Ok(t)
    }

    /// One POST of `body`: the status and body of a 2xx response.
    async fn attempt(
        &self,
        ch: &Target,
        what: &str,
        body: &impl serde::Serialize,
        idempotency: &str,
        cx: &Cx,
    ) -> Result<(StatusCode, Vec<u8>), Failure> {
        let mut req = ch.request.json(&self.http, body, cx);
        if let Ok(v) = HeaderValue::from_str(idempotency) {
            req = req.header(HeaderName::from_static(IDEMPOTENCY_HEADER), v);
        }
        let sent = req.send();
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
            let e = status_error(what, status, &body);
            return Err(if retryable_status(status) { Failure::Retry(e) } else { Failure::Final(e) });
        }
        Ok((status, body))
    }

    /// POST `body` to `person`, retrying as their `retry:` says: the 2xx response.
    async fn post(
        &self,
        person: &PersonDecl,
        what: &str,
        body: &impl serde::Serialize,
        idempotency: &str,
        cx: &Cx,
    ) -> Result<(StatusCode, Vec<u8>), HostError> {
        let ch = self
            .target(person)
            .map_err(|e| HostError::failed(format!("ask.{}.{}: {e}", person.name, channel_kind::HTTP)))?;
        let mut n = 0;
        loop {
            tracing::debug!(to = %person.name, key = %idempotency, attempt = n + 1, "posting to a person");
            match self.attempt(&ch, what, body, idempotency, cx).await {
                Ok(got) => return Ok(got),
                Err(Failure::Final(e)) => return Err(e),
                Err(Failure::Retry(e)) => {
                    let pause = backoff(ch.retry.backoff, n);
                    let out_of_time = cx.remaining().is_some_and(|left| left <= pause);
                    if n >= ch.retry.attempts || out_of_time {
                        return Err(e);
                    }
                    tracing::warn!(to = %person.name, key = %idempotency, error = %e, "posting failed; retrying");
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

/// A 2xx response: `{"answer": ...}` answers; anything else defers.
fn reply(status: StatusCode, body: &[u8]) -> HumanReply {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(mut o)) if o.contains_key("answer") => {
            HumanReply::Answer(o.remove("answer").unwrap_or_default())
        }
        _ => {
            tracing::debug!(%status, body = %excerpt(body), "the receiver took the question; it answers through resume");
            HumanReply::Defer
        }
    }
}

#[async_trait]
impl HumanChannel for HttpChannel {
    fn kind(&self) -> &str {
        channel_kind::HTTP
    }

    /// Check the person's `http` config. The message does not say where: the caller
    /// reports it at `ask.<name>.http`.
    fn check(&self, person: &PersonDecl) -> Result<(), String> {
        self.target(person).map(|_| ())
    }

    async fn ask(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        let what = format!("asking `{}`", person.name);
        let key = format!("{}/{}", request.run_id, request.key);
        let (status, body) = self.post(person, &what, request, &key, cx).await?;
        Ok(reply(status, &body))
    }

    async fn say(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        let what = format!("telling `{}`", person.name);
        let key = format!("{}/{}", request.run_id, request.key);
        let mut body = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        body["type"] = Value::String("say".into());
        self.post(person, &what, &body, &key, cx).await.map(|_| ())
    }
}

/// The `pause` channel: nothing is sent; every ask pauses the run until the answer comes
/// through `resume` (REST, AG-UI, A2A). Server mode also uses it for `cli` people and for
/// people declared `{}` that `provide:` does not supply.
#[derive(Clone, Copy, Debug, Default)]
pub struct PauseChannel;

#[async_trait]
impl HumanChannel for PauseChannel {
    fn kind(&self) -> &str {
        channel_kind::PAUSE
    }

    async fn ask(&self, _person: &PersonDecl, _request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
}
