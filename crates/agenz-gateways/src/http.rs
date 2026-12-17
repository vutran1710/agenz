//! Shared HTTP and SSE plumbing: one `reqwest::Client` per adapter, deadline and
//! cancellation handling, error mapping and `Retry-After` parsing.

use std::future::Future;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agenz_model::{GatewayError, Value};
use agenz_ports::Cx;
use eventsource_stream::{Event, EventStreamError, Eventsource};
use futures::{Stream, StreamExt};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{RequestBuilder, Response};

const USER_AGENT: &str = concat!("agenz/", env!("CARGO_PKG_VERSION"));

/// Longest provider error text kept in a message.
const MAX_ERROR_TEXT: usize = 500;

/// An HTTP client plus the static headers (auth, versions, extras) of one adapter.
#[derive(Clone, Debug)]
pub(crate) struct Http {
    client: reqwest::Client,
    headers: HeaderMap,
}

impl Http {
    pub(crate) fn new(headers: HeaderMap) -> Result<Self, GatewayError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| GatewayError::Config(format!("cannot build the HTTP client: {e}")))?;
        Ok(Http { client, headers })
    }

    /// POST `body` as JSON; a non-2xx status becomes an error.
    pub(crate) async fn post_json(
        &self,
        url: &str,
        body: &Value,
        cx: &Cx,
        stream: bool,
    ) -> Result<Response, GatewayError> {
        let rb = self
            .client
            .post(url)
            .headers(self.headers.clone())
            .header(ACCEPT, if stream { "text/event-stream" } else { "application/json" })
            .json(body);
        send(rb, cx).await
    }

    /// GET `url`; a non-2xx status becomes an error.
    pub(crate) async fn get(&self, url: &str, cx: &Cx) -> Result<Response, GatewayError> {
        let rb = self.client.get(url).headers(self.headers.clone()).header(ACCEPT, "application/json");
        send(rb, cx).await
    }
}

async fn send(mut rb: RequestBuilder, cx: &Cx) -> Result<Response, GatewayError> {
    if let Some(tp) = cx.trace.traceparent() {
        rb = rb.header("traceparent", tp);
    }
    if let Some(rem) = cx.remaining() {
        if rem.is_zero() {
            return Err(GatewayError::Timeout);
        }
        rb = rb.timeout(rem);
    }
    let resp = rb.send().await.map_err(map_reqwest)?;
    let status = resp.status();
    tracing::debug!(status = status.as_u16(), url = %resp.url(), "gateway response");
    if status.is_success() { Ok(resp) } else { Err(error_from_response(resp).await) }
}

/// Run `fut`, stopping promptly on `cx.cancel` (→ `Cancelled`) or `cx.deadline` (→ `Timeout`).
/// Dropping the future aborts the HTTP request.
pub(crate) async fn guarded<T>(cx: &Cx, fut: impl Future<Output = Result<T, GatewayError>>) -> Result<T, GatewayError> {
    let deadline = cx.deadline;
    let past = |d: Option<Instant>| d.is_some_and(|d| d <= Instant::now());
    if cx.is_cancelled() {
        return Err(if past(deadline) { GatewayError::Timeout } else { GatewayError::Cancelled });
    }
    if past(deadline) {
        return Err(GatewayError::Timeout);
    }
    let expire = async move {
        match deadline {
            Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = cx.cancel.cancelled() => Err(if past(deadline) { GatewayError::Timeout } else { GatewayError::Cancelled }),
        _ = expire => Err(GatewayError::Timeout),
        r = fut => r,
    }
}

/// Map a transport error.
pub(crate) fn map_reqwest(e: reqwest::Error) -> GatewayError {
    if e.is_timeout() {
        GatewayError::Timeout
    } else if e.is_decode() {
        GatewayError::Decode(error_chain(&e))
    } else if e.is_builder() {
        GatewayError::Config(error_chain(&e))
    } else {
        GatewayError::Connection(error_chain(&e))
    }
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(c) = src {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        src = c.source();
    }
    s
}

/// Turn a non-2xx response into an error, with `Retry-After` and the provider's message.
pub(crate) async fn error_from_response(resp: Response) -> GatewayError {
    let status = resp.status();
    let retry_after = parse_retry_after(resp.headers(), SystemTime::now());
    let body = resp.bytes().await.unwrap_or_default();
    let mut message = error_message(&body);
    if message.is_empty() {
        message = status.canonical_reason().unwrap_or("request failed").to_string();
    }
    GatewayError::from_status(status.as_u16(), retry_after, message)
}

/// The human-readable message of a provider error body.
///
/// Understands OpenAI/OpenRouter `{"error":{"message","type"?,"code"?}}`, Anthropic
/// `{"type":"error","error":{"type","message"}}`, Cloudflare `{"errors":[{"message"}]}`
/// and `{"message"}`; otherwise the raw text, truncated.
pub(crate) fn error_message(body: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        if let Some(m) = json_error_message(&v) {
            return m;
        }
    }
    truncate(String::from_utf8_lossy(body).trim(), MAX_ERROR_TEXT)
}

pub(crate) fn json_error_message(v: &Value) -> Option<String> {
    let from_obj = |e: &Value| -> Option<String> {
        let msg = e.get("message").and_then(Value::as_str)?;
        Some(match e.get("type").and_then(Value::as_str) {
            Some(t) if !t.is_empty() && !msg.contains(t) => format!("{t}: {msg}"),
            _ => msg.to_string(),
        })
    };
    match v.get("error") {
        Some(Value::String(s)) => return Some(s.clone()),
        Some(e @ Value::Object(_)) => {
            if let Some(m) = from_obj(e) {
                return Some(m);
            }
        }
        _ => {}
    }
    if let Some(m) = v.get("errors").and_then(|e| e.get(0)).and_then(from_obj) {
        return Some(m);
    }
    v.get("message").and_then(Value::as_str).map(str::to_string)
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// `retry-after-ms`, else `Retry-After` as delta-seconds or an HTTP-date.
pub(crate) fn parse_retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
    if let Some(ms) = header("retry-after-ms").and_then(|s| s.parse::<f64>().ok()) {
        if let Ok(d) = Duration::try_from_secs_f64(ms / 1000.0) {
            return Some(d);
        }
    }
    let v = header(RETRY_AFTER.as_str())?;
    if let Ok(secs) = v.parse::<f64>() {
        return Duration::try_from_secs_f64(secs).ok();
    }
    let at = parse_http_date(v)?;
    Some(at.duration_since(now).unwrap_or(Duration::ZERO))
}

/// Parse an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
fn parse_http_date(s: &str) -> Option<SystemTime> {
    let mut it = s.split_whitespace();
    let _weekday = it.next()?;
    let day: u32 = it.next()?.parse().ok()?;
    let month: u32 = match it.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = it.next()?.parse().ok()?;
    let mut hms = it.next()?.split(':');
    let h: u64 = hms.next()?.parse().ok()?;
    let m: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if it.next()? != "GMT" || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(UNIX_EPOCH + Duration::from_secs(days as u64 * 86_400 + h * 3600 + m * 60 + sec))
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Whether the response is an SSE stream (some OpenAI-compatible servers ignore `stream`).
pub(crate) fn is_event_stream(resp: &Response) -> bool {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"))
}

/// Read the whole body as JSON.
pub(crate) async fn read_json(resp: Response) -> Result<Value, GatewayError> {
    let bytes = resp.bytes().await.map_err(map_reqwest)?;
    serde_json::from_slice(&bytes).map_err(|e| {
        GatewayError::Decode(format!("invalid JSON ({e}): {}", truncate(&String::from_utf8_lossy(&bytes), 200)))
    })
}

/// The response body as SSE events. Comment lines (`: OPENROUTER PROCESSING`) are skipped.
pub(crate) fn sse(resp: Response) -> impl Stream<Item = Result<Event, GatewayError>> + Send {
    resp.bytes_stream().eventsource().map(|r| {
        r.map_err(|e| match e {
            EventStreamError::Transport(e) => map_reqwest(e),
            other => GatewayError::Decode(format!("invalid event stream: {other}")),
        })
    })
}

/// Parse one SSE `data` payload as JSON.
pub(crate) fn event_json(data: &str) -> Result<Value, GatewayError> {
    serde_json::from_str(data)
        .map_err(|e| GatewayError::Decode(format!("invalid stream event ({e}): {}", truncate(data, 200))))
}

/// The error a stream that ends early produces (retryable, like a dropped connection).
pub(crate) fn truncated_stream() -> GatewayError {
    GatewayError::Connection("the stream ended before the response was complete".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;
    use rstest::rstest;

    const DATE: &str = "Sun, 06 Nov 1994 08:49:37 GMT";
    /// [`DATE`] in seconds since the epoch.
    const DATE_SECS: u64 = 784_111_777;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_static(v));
        }
        h
    }

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[rstest]
    #[case::delta_seconds(&[("retry-after", "7")], SystemTime::now(), Some(Duration::from_secs(7)))]
    #[case::fractional_seconds(&[("retry-after", "1.5")], SystemTime::now(), Some(Duration::from_millis(1500)))]
    #[case::milliseconds_header_wins(
        &[("retry-after", "7"), ("retry-after-ms", "250")],
        SystemTime::now(),
        Some(Duration::from_millis(250))
    )]
    #[case::negative_seconds(&[("retry-after", "-3")], SystemTime::now(), None)]
    #[case::neither_seconds_nor_date(&[("retry-after", "soon")], SystemTime::now(), None)]
    #[case::no_header(&[], SystemTime::now(), None)]
    #[case::http_date_ahead(&[("retry-after", DATE)], at(DATE_SECS - 30), Some(Duration::from_secs(30)))]
    #[case::http_date_passed(&[("retry-after", DATE)], at(DATE_SECS + 30), Some(Duration::ZERO))]
    fn retry_after(
        #[case] pairs: &[(&'static str, &'static str)],
        #[case] now: SystemTime,
        #[case] expected: Option<Duration>,
    ) {
        assert_eq!(parse_retry_after(&headers(pairs), now), expected);
    }

    #[rstest]
    #[case::imf_fixdate(DATE, Some(DATE_SECS))]
    #[case::unknown_month("Sun, 06 Foo 1994 08:49:37 GMT", None)]
    fn http_date(#[case] s: &str, #[case] expected_secs: Option<u64>) {
        let secs = parse_http_date(s).map(|at| at.duration_since(UNIX_EPOCH).unwrap().as_secs());
        assert_eq!(secs, expected_secs);
    }

    #[test]
    fn days_from_civil_counts_from_the_epoch() {
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[rstest]
    #[case::openai(
        br#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#,
        "invalid_request_error: bad key"
    )]
    #[case::anthropic(
        br#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
        "rate_limit_error: slow down"
    )]
    #[case::numeric_code(br#"{"error":{"code":400,"message":"Invalid model"}}"#, "Invalid model")]
    #[case::cloudflare_errors_array(br#"{"success":false,"errors":[{"code":2009,"message":"denied"}]}"#, "denied")]
    #[case::plain_text(b"upstream exploded", "upstream exploded")]
    #[case::empty_body(b"", "")]
    fn error_messages(#[case] body: &[u8], #[case] expected: &str) {
        assert_eq!(error_message(body), expected);
    }
}
