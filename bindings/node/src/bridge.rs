//! The JavaScript host: [`agenz::Host`] implemented as a table of JavaScript callbacks.
//!
//! Every callback goes through one JavaScript dispatcher (a weak napi
//! `ThreadsafeFunction`, so an idle agent never keeps Node alive). A call is a message
//! `{"op": "call", "id", "kind", "name", "payload", "ctx"}`; the dispatcher runs the
//! registered function on the JavaScript thread and answers through
//! [`complete`] with `{"ok": true, "value"}`, `{"ok": true, "defer": true}` or
//! `{"ok": false, "error", "status"?, "retryAfterMs"?}`.
//!
//! Cancellation: when the engine cancels a call (`Cx.cancel`: step timeout, run
//! cancellation, a failing sibling branch) or drops it, the bridge sends
//! `{"op": "abort", "id"}` through the same function, so it reaches the dispatcher after
//! the call it aborts; the wrapper aborts that call's `AbortSignal`. A late answer is
//! discarded.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agenz::model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, PersonDecl};
use agenz::ports::{Cx, Host, HumanReply, Registry, StateView, async_trait};
use napi::Status;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode, UnknownReturnValue};
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// The wrapper's dispatcher: `(message: string) => void`.
pub type DispatchFn = ThreadsafeFunction<String, UnknownReturnValue, String, Status, false, true>;

static NEXT_ID: AtomicI64 = AtomicI64::new(1);
static PENDING: LazyLock<Mutex<HashMap<i64, oneshot::Sender<String>>>> = LazyLock::new(Default::default);

/// Deliver a callback's answer. Unknown ids (cancelled or abandoned calls) are ignored.
pub fn complete(id: i64, response: String) {
    let tx = PENDING.lock().ok().and_then(|mut m| m.remove(&id));
    if let Some(tx) = tx {
        let _ = tx.send(response);
    }
}

/// Sends messages to the JavaScript dispatcher.
pub struct Bridge {
    dispatch: DispatchFn,
}

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) enum Reply {
    Value(Value),
    Defer,
}

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) enum CallError {
    Cancelled,
    Failed { message: String, status: Option<u16>, retry_after: Option<Duration> },
}

impl CallError {
    fn failed(message: impl Into<String>) -> Self {
        CallError::Failed { message: message.into(), status: None, retry_after: None }
    }

    pub(crate) fn into_host(self) -> HostError {
        match self {
            CallError::Cancelled => HostError::Cancelled,
            CallError::Failed { message, .. } => HostError::Failed { message },
        }
    }

    /// A thrown error with a numeric `status` maps like an HTTP status (429 and 5xx are
    /// retried); any other throw is a connection error, which the model's retry policy
    /// retries.
    fn into_gateway(self) -> GatewayError {
        match self {
            CallError::Cancelled => GatewayError::Cancelled,
            CallError::Failed { message, status: Some(s), retry_after } => {
                GatewayError::from_status(s, retry_after, message)
            }
            CallError::Failed { message, status: None, .. } => GatewayError::Connection(message),
        }
    }
}

/// One call in flight. Dropping it before the answer arrives aborts the JavaScript call.
struct InFlight<'a> {
    bridge: &'a Bridge,
    id: i64,
    answered: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Ok(mut m) = PENDING.lock() {
            m.remove(&self.id);
        }
        if !self.answered {
            let msg = json!({ "op": "abort", "id": self.id }).to_string();
            let _ = self.bridge.dispatch.call(msg, ThreadsafeFunctionCallMode::NonBlocking);
        }
    }
}

fn ctx_json(cx: &Cx) -> Value {
    json!({
        "runId": cx.run_id.to_string(),
        "step": cx.step.as_str(),
        "branch": cx.branch,
        "attempt": cx.attempt,
        "deadlineMs": cx.deadline_ms,
        "traceparent": cx.trace.traceparent(),
    })
}

impl Bridge {
    pub fn new(dispatch: DispatchFn) -> Arc<Self> {
        Arc::new(Bridge { dispatch })
    }

    /// Call the JavaScript callback `kind`/`name` (`tool`, `handler`, `person`, `llm`,
    /// `channel`) with `payload` and wait for its answer.
    pub(crate) async fn call(&self, kind: &str, name: &str, payload: Value, cx: &Cx) -> Result<Reply, CallError> {
        if cx.cancel.is_cancelled() {
            return Err(CallError::Cancelled);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        PENDING.lock().map_err(|_| CallError::failed("host callback table is poisoned"))?.insert(id, tx);
        let mut flight = InFlight { bridge: self, id, answered: false };
        let msg =
            json!({ "op": "call", "id": id, "kind": kind, "name": name, "payload": payload, "ctx": ctx_json(cx) });
        let status = self.dispatch.call(msg.to_string(), ThreadsafeFunctionCallMode::NonBlocking);
        if status != Status::Ok {
            flight.answered = true;
            return Err(CallError::failed(format!("cannot call the JavaScript {kind} `{name}` ({status:?})")));
        }
        let answer = tokio::select! {
            r = rx => r,
            // Dropping `flight` sends the abort.
            _ = cx.cancel.cancelled() => return Err(CallError::Cancelled),
        };
        flight.answered = true;
        let text = answer.map_err(|_| CallError::failed(format!("the JavaScript {kind} `{name}` never answered")))?;
        parse_reply(&text)
    }
}

fn parse_reply(text: &str) -> Result<Reply, CallError> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| CallError::failed(format!("invalid callback envelope: {e}")))?;
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        if v.get("defer").and_then(Value::as_bool) == Some(true) {
            return Ok(Reply::Defer);
        }
        return Ok(Reply::Value(v.get("value").cloned().unwrap_or(Value::Null)));
    }
    let message = v.get("error").and_then(Value::as_str).unwrap_or("the callback failed").to_string();
    let status = v.get("status").and_then(Value::as_u64).and_then(|s| u16::try_from(s).ok());
    let retry_after = v.get("retryAfterMs").and_then(Value::as_u64).map(Duration::from_millis);
    Err(CallError::Failed { message, status, retry_after })
}

/// The host the facade sees. `registry` holds the names registered in JavaScript when
/// the agent was sealed.
pub struct JsHost {
    pub bridge: Arc<Bridge>,
    pub registry: Registry,
}

fn no_defer(what: &str, name: &str) -> HostError {
    HostError::failed(format!("{what} `{name}` returned Defer; only person handlers and channels may defer"))
}

#[async_trait]
impl Host for JsHost {
    fn registry(&self) -> Registry {
        self.registry.clone()
    }

    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        match self.bridge.call("tool", name, input, cx).await {
            Ok(Reply::Value(v)) => Ok(v),
            Ok(Reply::Defer) => Err(no_defer("tool", name)),
            Err(e) => Err(e.into_host()),
        }
    }

    /// `run:` steps: the payload is `{"input": <the step's with: value>, "state":
    /// <StateView>}`; the handler's return value is the step's result.
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError> {
        let state = serde_json::to_value(&state).map_err(|e| HostError::failed(e.to_string()))?;
        let payload = json!({ "input": input, "state": state });
        match self.bridge.call("handler", name, payload, cx).await {
            Ok(Reply::Value(v)) => Ok(v),
            Ok(Reply::Defer) => Err(no_defer("handler", name)),
            Err(e) => Err(e.into_host()),
        }
    }

    /// Questions go to the person handler registered for `person` (`user` when the
    /// agent has no `ask:` block). Without one, JavaScript has no say: the facade only
    /// calls this host for people it registered.
    async fn ask_person(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        if !self.registry.has_person(&person.name) {
            return Ok(HumanReply::Defer);
        }
        let payload = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        match self.bridge.call("person", &person.name, payload, cx).await {
            Ok(Reply::Value(v)) => Ok(HumanReply::Answer(v)),
            Ok(Reply::Defer) => Ok(HumanReply::Defer),
            Err(e) => Err(e.into_host()),
        }
    }

    async fn custom_llm(&self, gateway: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        let payload = serde_json::to_value(&request).map_err(|e| GatewayError::Config(e.to_string()))?;
        match self.bridge.call("llm", gateway, payload, cx).await {
            Ok(Reply::Value(v)) => serde_json::from_value(v).map_err(|e| {
                GatewayError::Decode(format!("custom gateway `{gateway}` returned an invalid response: {e}"))
            }),
            Ok(Reply::Defer) => Err(GatewayError::Unsupported(format!("custom gateway `{gateway}` returned Defer"))),
            Err(e) => Err(e.into_gateway()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use agenz::model::{GatewayError, HostError};
    use rstest::rstest;
    use serde_json::json;

    use super::{CallError, Reply, parse_reply};

    fn failed(message: &str, status: Option<u16>, retry_after: Option<u64>) -> CallError {
        CallError::Failed { message: message.into(), status, retry_after: retry_after.map(Duration::from_millis) }
    }

    #[rstest]
    #[case::value(r#"{"ok":true,"value":{"amount":40}}"#, Ok(Reply::Value(json!({"amount": 40}))))]
    #[case::undefined_is_null(r#"{"ok":true}"#, Ok(Reply::Value(json!(null))))]
    #[case::defer(r#"{"ok":true,"defer":true}"#, Ok(Reply::Defer))]
    #[case::thrown(r#"{"ok":false,"error":"db down"}"#, Err(failed("db down", None, None)))]
    #[case::thrown_with_status(
        r#"{"ok":false,"error":"busy","status":503,"retryAfterMs":20}"#,
        Err(failed("busy", Some(503), Some(20)))
    )]
    #[case::status_out_of_range(r#"{"ok":false,"error":"x","status":70000}"#, Err(failed("x", None, None)))]
    #[case::no_message(r#"{"ok":false}"#, Err(failed("the callback failed", None, None)))]
    fn envelopes_parse(#[case] text: &str, #[case] want: Result<Reply, CallError>) {
        assert_eq!(parse_reply(text), want);
    }

    #[test]
    fn a_broken_envelope_is_a_failure() {
        assert!(
            matches!(parse_reply("not json"), Err(CallError::Failed { message, .. }) if message.starts_with("invalid callback envelope"))
        );
    }

    #[rstest]
    #[case::cancelled(CallError::Cancelled, HostError::Cancelled)]
    #[case::failed(failed("boom", Some(500), None), HostError::Failed { message: "boom".into() })]
    fn callback_errors_become_host_errors(#[case] e: CallError, #[case] want: HostError) {
        assert_eq!(e.into_host(), want);
    }

    #[rstest]
    #[case::cancelled(CallError::Cancelled, GatewayError::Cancelled)]
    #[case::no_status_is_a_connection_error(failed("fetch failed", None, None), GatewayError::Connection("fetch failed".into()))]
    #[case::client(failed("bad", Some(400), None), GatewayError::Client { status: 400, message: "bad".into() })]
    #[case::rate_limited(
        failed("slow down", Some(429), Some(250)),
        GatewayError::RateLimited { retry_after: Some(Duration::from_millis(250)), message: "slow down".into() }
    )]
    #[case::server(failed("oops", Some(502), None), GatewayError::Server { status: 502, retry_after: None, message: "oops".into() })]
    #[case::request_timeout(failed("slow", Some(408), None), GatewayError::Timeout)]
    fn callback_errors_become_gateway_errors(#[case] e: CallError, #[case] want: GatewayError) {
        let got = e.into_gateway();
        assert_eq!(got, want);
    }

    #[rstest]
    #[case::connection(failed("x", None, None), true)]
    #[case::client(failed("x", Some(400), None), false)]
    #[case::rate_limited(failed("x", Some(429), None), true)]
    #[case::server(failed("x", Some(503), None), true)]
    fn retryability_follows_the_status(#[case] e: CallError, #[case] retryable: bool) {
        assert_eq!(e.into_gateway().retryable(), retryable);
    }
}
