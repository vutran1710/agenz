//! HTTP plumbing shared by tools, handlers, the `http` channel and the MCP client:
//! context headers, deadlines and cancellation, and error mapping.

use std::future::Future;
use std::time::Duration;

use agenz_model::{HostError, Value};
use agenz_ports::Cx;
use indexmap::IndexMap;
use reqwest::header::{ACCEPT, HeaderMap, HeaderName, HeaderValue};
use reqwest::{StatusCode, Url};

/// Longest body excerpt quoted in an error message.
const EXCERPT_LEN: usize = 512;

pub(crate) fn parse_url(url: &str) -> Result<Url, String> {
    let u = Url::parse(url.trim()).map_err(|e| format!("invalid url `{url}`: {e}"))?;
    match u.scheme() {
        "http" | "https" => Ok(u),
        s => Err(format!("invalid url `{url}`: scheme must be http or https, not `{s}`")),
    }
}

pub(crate) fn header_map(headers: &IndexMap<String, String>) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes()).map_err(|_| format!("invalid header name `{k}`"))?;
        // Never echo the value: it is usually a secret.
        let mut value = HeaderValue::from_str(v.trim()).map_err(|_| format!("invalid value for header `{k}`"))?;
        value.set_sensitive(true);
        map.append(name, value);
    }
    Ok(map)
}

/// Headers sent on every call: `Accept`, the configured headers, then the run context
/// (`traceparent`, `X-Agenz-Run-Id`, `X-Agenz-Step`), which wins over configuration.
pub(crate) fn request_headers(configured: &HeaderMap, cx: &Cx, accept: &'static str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(ACCEPT, HeaderValue::from_static(accept));
    for (k, v) in configured {
        h.insert(k.clone(), v.clone());
    }
    if let Some(tp) = cx.trace.traceparent()
        && let Ok(v) = HeaderValue::from_str(&tp)
    {
        h.insert(HeaderName::from_static("traceparent"), v);
    }
    if let Ok(v) = HeaderValue::from_str(&cx.run_id.to_string()) {
        h.insert(HeaderName::from_static("x-agenz-run-id"), v);
    }
    if let Ok(v) = HeaderValue::from_str(cx.step.as_str()) {
        h.insert(HeaderName::from_static("x-agenz-step"), v);
    }
    h
}

/// The effective time limit: the sooner of `timeout` and the context's deadline.
pub(crate) fn effective_timeout(timeout: Option<Duration>, cx: &Cx) -> Option<Duration> {
    match (timeout, cx.remaining()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Run `fut` under the effective timeout and the context's cancellation token.
pub(crate) async fn guarded<T>(
    cx: &Cx,
    timeout: Option<Duration>,
    fut: impl Future<Output = Result<T, HostError>>,
) -> Result<T, HostError> {
    if cx.is_cancelled() {
        return Err(HostError::Cancelled);
    }
    let limit = effective_timeout(timeout, cx);
    if limit == Some(Duration::ZERO) {
        return Err(HostError::Timeout);
    }
    let timed = async move {
        match limit {
            Some(d) => tokio::time::timeout(d, fut).await.unwrap_or(Err(HostError::Timeout)),
            None => fut.await,
        }
    };
    tokio::select! {
        biased;
        _ = cx.cancel.cancelled() => Err(HostError::Cancelled),
        r = timed => r,
    }
}

/// A transport error, without the URL (it may carry secrets) but with its causes.
pub(crate) fn transport_error(what: &str, e: reqwest::Error) -> HostError {
    if e.is_timeout() {
        return HostError::Timeout;
    }
    let e = e.without_url();
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    HostError::failed(format!("{what}: {msg}"))
}

/// The start of a response body, for error messages.
pub(crate) fn excerpt(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if text.len() <= EXCERPT_LEN {
        return text.to_string();
    }
    let mut end = EXCERPT_LEN;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

pub(crate) fn status_error(what: &str, status: StatusCode, body: &[u8]) -> HostError {
    let ex = excerpt(body);
    if ex.is_empty() {
        HostError::failed(format!("{what}: HTTP {status}"))
    } else {
        HostError::failed(format!("{what}: HTTP {status}: {ex}"))
    }
}

/// Put the top-level scalars of `input` in the query string of `url`. Arrays of
/// scalars repeat the key; `null` is skipped; nested objects are an error.
pub(crate) fn add_query(url: &mut Url, input: &Value, what: &str) -> Result<(), HostError> {
    let obj = match input {
        Value::Null => return Ok(()),
        Value::Object(o) => o,
        other => {
            return Err(HostError::failed(format!(
                "{what}: a GET tool needs an object input, found {}",
                agenz_model::json::kind_name(other)
            )));
        }
    };
    let mut pairs = url.query_pairs_mut();
    for (k, v) in obj {
        match v {
            Value::Null => {}
            Value::Array(items) => {
                for item in items {
                    match scalar_text(item) {
                        Some(s) => {
                            pairs.append_pair(k, &s);
                        }
                        None if item.is_null() => {}
                        None => {
                            return Err(HostError::failed(format!(
                                "{what}: input field `{k}` holds a nested value, which GET cannot send"
                            )));
                        }
                    }
                }
            }
            other => match scalar_text(other) {
                Some(s) => {
                    pairs.append_pair(k, &s);
                }
                None => {
                    return Err(HostError::failed(format!(
                        "{what}: input field `{k}` is an object, which GET cannot send"
                    )));
                }
            },
        }
    }
    drop(pairs);
    // `query_pairs_mut` leaves a bare `?` when nothing was added.
    if url.query() == Some("") {
        url.set_query(None);
    }
    Ok(())
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}
