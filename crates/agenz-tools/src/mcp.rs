//! A small MCP client: call one tool on a remote server over Streamable HTTP. (Servers
//! started locally over stdio are in `mcp_stdio`.)
//!
//! Two protocol eras are in use. The latest revision (2026-07-28) has no handshake and
//! no sessions: every request carries its version in `params._meta` and in headers.
//! Most deployed servers still speak 2025-11-25 (or 2025-03-26 / 2025-06-18), which need
//! `initialize`, `notifications/initialized` and an optional `Mcp-Session-Id`.
//!
//! Following the spec's dual-era strategy, the first call to a server is a modern
//! request. A `400` (or `404`) whose body is not a recognized modern error means a
//! legacy server: the client initializes and uses the legacy flow from then on. The
//! detected era and the legacy session are cached per server (URL and headers).
//! Responses may be JSON or a request-scoped SSE stream; both are handled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{HostError, Value, json};
use agenz_ports::Cx;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{StatusCode, Url};

use crate::http::{excerpt, request_headers, status_error, transport_error};

/// The latest protocol revision (no handshake, no sessions).
pub(crate) const MODERN_VERSION: &str = "2026-07-28";
/// The legacy revision requested in `initialize`.
pub(crate) const LEGACY_VERSION: &str = "2025-11-25";
/// Legacy revisions this client accepts from `initialize` (all Streamable HTTP).
pub(crate) const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

pub(crate) const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_HEADER_MISMATCH: i64 = -32020;
const ERR_MISSING_CAPABILITY: i64 = -32021;
pub(crate) const ERR_UNSUPPORTED_VERSION: i64 = -32022;

const ACCEPT_BOTH: &str = "application/json, text/event-stream";
const MAX_LIST_PAGES: usize = 50;

/// A configured MCP tool.
#[derive(Clone, Debug)]
pub(crate) struct McpTool {
    pub endpoint: Url,
    pub tool: String,
    pub headers: HeaderMap,
    pub timeout: Option<Duration>,
    /// Cache key of the server: endpoint plus configured headers (a session belongs to
    /// one set of credentials).
    key: String,
}

impl McpTool {
    pub fn new(endpoint: Url, tool: String, headers: HeaderMap, timeout: Option<Duration>) -> Self {
        let mut key = endpoint.to_string();
        for (k, v) in &headers {
            key.push('\n');
            key.push_str(k.as_str());
            key.push('=');
            key.push_str(&String::from_utf8_lossy(v.as_bytes()));
        }
        McpTool { endpoint, tool, headers, timeout, key }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Era {
    #[default]
    Unknown,
    Modern,
    Legacy {
        version: String,
        session: Option<String>,
    },
}

#[derive(Debug, Default)]
struct ServerState {
    era: Era,
    /// Tool name -> (argument, header suffix) pairs from `x-mcp-header` annotations,
    /// fetched lazily the first time a modern server reports a header mismatch.
    params: HashMap<String, Vec<(String, String)>>,
}

type Slot = Arc<tokio::sync::Mutex<ServerState>>;

/// What came back for one POST.
enum Reply {
    /// The JSON-RPC response to our request, and the session id header if any.
    Rpc { msg: Value, session: Option<String> },
    /// A 2xx without a response (notifications).
    Accepted,
    /// A non-2xx status.
    Status { status: StatusCode, body: Vec<u8> },
}

/// How a modern request turned out.
enum Modern {
    Rpc(Value),
    /// The server is legacy: initialize and retry. Carries what the server said.
    Legacy(String),
    /// `-32020`: the server wants `Mcp-Param-*` headers we did not send.
    HeaderMismatch(String),
}

enum Legacy {
    Rpc(Value),
    SessionExpired,
}

/// Calls tools on MCP servers, caching each server's era and session.
#[derive(Debug)]
pub(crate) struct McpClient {
    http: reqwest::Client,
    servers: Mutex<HashMap<String, Slot>>,
    ids: AtomicU64,
}

impl McpClient {
    pub fn new(http: reqwest::Client) -> Self {
        McpClient { http, servers: Mutex::new(HashMap::new()), ids: AtomicU64::new(1) }
    }

    fn slot(&self, key: &str) -> Slot {
        let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(servers.entry(key.to_string()).or_default())
    }

    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    /// Call `t` with `args`. `what` names the tool in error messages.
    pub async fn call(&self, t: &McpTool, what: &str, args: Value, cx: &Cx) -> Result<Value, HostError> {
        let args = match args {
            Value::Null => json!({}),
            Value::Object(_) => args,
            other => {
                return Err(HostError::failed(format!(
                    "{what}: MCP tool arguments must be an object, found {}",
                    agenz_model::json::kind_name(&other)
                )));
            }
        };
        let slot = self.slot(&t.key);
        let mut fetched_params = false;
        let mut fell_back = false;
        let mut reinitialized = false;

        loop {
            // While the era is unknown, hold the server's lock so only one call probes
            // (and possibly initializes); the others wait and reuse the result.
            let mut guard = Some(slot.lock().await);
            let (era, params) = {
                let st = guard.as_ref().expect("held");
                (st.era.clone(), st.params.get(&t.tool).cloned().unwrap_or_default())
            };
            if era != Era::Unknown {
                guard = None;
            }

            match era {
                Era::Unknown | Era::Modern => {
                    let probing = era == Era::Unknown;
                    match self.modern_call(t, what, &args, &params, probing, cx).await? {
                        Modern::Rpc(msg) => {
                            if let Some(mut st) = guard {
                                st.era = Era::Modern;
                            }
                            return tool_result(what, msg);
                        }
                        Modern::HeaderMismatch(message) => {
                            if fetched_params {
                                return Err(HostError::failed(format!(
                                    "{what}: MCP server rejected the request headers: {message}"
                                )));
                            }
                            fetched_params = true;
                            let found = self.fetch_param_headers(t, what, cx).await?;
                            let mut st = match guard {
                                Some(g) => g,
                                None => slot.lock().await,
                            };
                            st.era = Era::Modern;
                            st.params.insert(t.tool.clone(), found);
                        }
                        Modern::Legacy(reason) => {
                            if fell_back {
                                return Err(HostError::failed(format!(
                                    "{what}: MCP server rejected both protocol eras ({reason})"
                                )));
                            }
                            fell_back = true;
                            let mut st = match guard {
                                Some(g) => g,
                                None => slot.lock().await,
                            };
                            // Another call may have initialized meanwhile.
                            if !matches!(st.era, Era::Legacy { .. }) {
                                st.era = match self.initialize(t, what, cx).await {
                                    Ok(era) => era,
                                    // Neither era worked: say what each attempt got.
                                    Err(HostError::Failed { message }) => {
                                        return Err(HostError::failed(format!(
                                            "{message} (the {MODERN_VERSION} request was refused first: {reason})"
                                        )));
                                    }
                                    Err(e) => return Err(e),
                                };
                            }
                        }
                    }
                }
                Era::Legacy { version, session } => {
                    match self.legacy_call(t, what, &args, &version, session.as_deref(), cx).await? {
                        Legacy::Rpc(msg) => return tool_result(what, msg),
                        Legacy::SessionExpired => {
                            if reinitialized {
                                return Err(HostError::failed(format!(
                                    "{what}: MCP session expired again after re-initializing"
                                )));
                            }
                            reinitialized = true;
                            let mut st = slot.lock().await;
                            // Re-initialize unless another call already replaced the session.
                            if st.era == (Era::Legacy { version, session }) {
                                st.era = self.initialize(t, what, cx).await?;
                            }
                        }
                    }
                }
            }
        }
    }

    // ----- modern (2026-07-28) -------------------------------------------------------

    fn modern_headers(&self, t: &McpTool, cx: &Cx, method: &str, name: Option<&str>) -> HeaderMap {
        let mut h = request_headers(&t.headers, cx, ACCEPT_BOTH);
        h.insert(HeaderName::from_static("mcp-protocol-version"), HeaderValue::from_static(MODERN_VERSION));
        if let Ok(v) = HeaderValue::from_str(method) {
            h.insert(HeaderName::from_static("mcp-method"), v);
        }
        if let Some(n) = name
            && let Ok(v) = HeaderValue::from_str(&encode_header_value(n))
        {
            h.insert(HeaderName::from_static("mcp-name"), v);
        }
        h
    }

    async fn modern_call(
        &self,
        t: &McpTool,
        what: &str,
        args: &Value,
        params: &[(String, String)],
        probing: bool,
        cx: &Cx,
    ) -> Result<Modern, HostError> {
        let mut headers = self.modern_headers(t, cx, "tools/call", Some(&t.tool));
        for (arg, suffix) in params {
            let Some(text) = args.get(arg).and_then(primitive_text) else { continue };
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(format!("mcp-param-{}", suffix.to_ascii_lowercase()).as_bytes()),
                HeaderValue::from_str(&encode_header_value(&text)),
            ) {
                headers.insert(name, value);
            }
        }
        let id = self.next_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": t.tool, "arguments": args, "_meta": modern_meta() },
        });
        let reply = self.post(t, what, headers, &body, Some(id), false).await?;
        classify_modern(what, reply, probing)
    }

    /// Read the tool's `x-mcp-header` annotations from `tools/list`.
    async fn fetch_param_headers(&self, t: &McpTool, what: &str, cx: &Cx) -> Result<Vec<(String, String)>, HostError> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let id = self.next_id();
            let mut params = json!({ "_meta": modern_meta() });
            if let Some(c) = &cursor {
                params["cursor"] = json!(c);
            }
            let body = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": params });
            let headers = self.modern_headers(t, cx, "tools/list", None);
            let msg = match self.post(t, what, headers, &body, Some(id), false).await? {
                Reply::Rpc { msg, .. } => msg,
                Reply::Status { status, body } => {
                    return Err(status_error(&format!("{what}: tools/list"), status, &body));
                }
                Reply::Accepted => return Err(HostError::failed(format!("{what}: tools/list returned no response"))),
            };
            if let Some(err) = msg.get("error") {
                return Err(HostError::failed(format!("{what}: tools/list failed: {}", rpc_error_text(err))));
            }
            let result = msg.get("result").cloned().unwrap_or(Value::Null);
            let tools = result.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
            if let Some(tool) = tools.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(t.tool.as_str())) {
                let mut out = Vec::new();
                if let Some(props) = tool.pointer("/inputSchema/properties").and_then(Value::as_object) {
                    for (arg, schema) in props {
                        if let Some(h) = schema.get("x-mcp-header").and_then(Value::as_str) {
                            out.push((arg.clone(), h.to_string()));
                        }
                    }
                }
                return Ok(out);
            }
            match result.get("nextCursor").and_then(Value::as_str) {
                Some(c) if !c.is_empty() => cursor = Some(c.to_string()),
                _ => break,
            }
        }
        Err(HostError::failed(format!("{what}: MCP server does not list tool `{}`", t.tool)))
    }

    // ----- legacy (2025-03-26 … 2025-11-25) ------------------------------------------

    fn legacy_headers(&self, t: &McpTool, cx: &Cx, version: &str, session: Option<&str>) -> HeaderMap {
        let mut h = request_headers(&t.headers, cx, ACCEPT_BOTH);
        if let Ok(v) = HeaderValue::from_str(version) {
            h.insert(HeaderName::from_static("mcp-protocol-version"), v);
        }
        if let Some(s) = session
            && let Ok(v) = HeaderValue::from_str(s)
        {
            h.insert(HeaderName::from_static("mcp-session-id"), v);
        }
        h
    }

    /// `initialize` + `notifications/initialized`.
    async fn initialize(&self, t: &McpTool, what: &str, cx: &Cx) -> Result<Era, HostError> {
        let id = self.next_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": { "protocolVersion": LEGACY_VERSION, "capabilities": {}, "clientInfo": client_info() },
        });
        let headers = request_headers(&t.headers, cx, ACCEPT_BOTH);
        let (msg, session) = match self.post(t, what, headers, &body, Some(id), true).await? {
            Reply::Rpc { msg, session } => (msg, session),
            Reply::Status { status, body } => {
                return Err(status_error(&format!("{what}: MCP initialize"), status, &body));
            }
            Reply::Accepted => return Err(HostError::failed(format!("{what}: MCP initialize returned no response"))),
        };
        if let Some(err) = msg.get("error") {
            return Err(HostError::failed(format!("{what}: MCP initialize failed: {}", rpc_error_text(err))));
        }
        let version = msg
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::failed(format!("{what}: MCP initialize result has no protocolVersion")))?
            .to_string();
        if !LEGACY_VERSIONS.contains(&version.as_str()) {
            return Err(HostError::failed(format!(
                "{what}: MCP server speaks protocol version {version}, which this client does not support"
            )));
        }
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let headers = self.legacy_headers(t, cx, &version, session.as_deref());
        match self.post(t, what, headers, &note, None, true).await {
            Ok(Reply::Status { status, body }) => {
                tracing::warn!(tool = %t.tool, %status, body = %excerpt(&body), "MCP server rejected notifications/initialized");
            }
            Err(e) => tracing::warn!(tool = %t.tool, error = %e, "could not send MCP notifications/initialized"),
            Ok(_) => {}
        }
        tracing::debug!(tool = %t.tool, %version, session = session.is_some(), "MCP legacy session initialized");
        Ok(Era::Legacy { version, session })
    }

    async fn legacy_call(
        &self,
        t: &McpTool,
        what: &str,
        args: &Value,
        version: &str,
        session: Option<&str>,
        cx: &Cx,
    ) -> Result<Legacy, HostError> {
        let headers = self.legacy_headers(t, cx, version, session);
        let id = self.next_id();
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": t.tool, "arguments": args },
        });
        // Legacy servers learn about cancellation (and timeouts) only through
        // `notifications/cancelled`; send it if this call is abandoned.
        let mut notice = CancelNotice::new(self.http.clone(), t.endpoint.clone(), headers.clone(), id);
        let reply = self.post(t, what, headers, &body, Some(id), true).await;
        notice.disarm();
        match reply? {
            Reply::Rpc { msg, .. } => Ok(Legacy::Rpc(msg)),
            Reply::Status { status: StatusCode::NOT_FOUND, .. } if session.is_some() => Ok(Legacy::SessionExpired),
            Reply::Status { status, body } => Err(status_error(what, status, &body)),
            Reply::Accepted => Err(HostError::failed(format!("{what}: MCP server returned no response"))),
        }
    }

    // ----- transport -----------------------------------------------------------------

    /// POST one JSON-RPC message. With `id`, wait for the response to it (JSON or SSE).
    /// `legacy` allows answering server-to-client requests on the stream.
    async fn post(
        &self,
        t: &McpTool,
        what: &str,
        headers: HeaderMap,
        body: &Value,
        id: Option<u64>,
        legacy: bool,
    ) -> Result<Reply, HostError> {
        let resp = self
            .http
            .post(t.endpoint.clone())
            .headers(headers.clone())
            .json(body)
            .send()
            .await
            .map_err(|e| transport_error(what, e))?;
        let status = resp.status();
        let session = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_string);
        if !status.is_success() {
            let body = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
            return Ok(Reply::Status { status, body });
        }
        let Some(id) = id else { return Ok(Reply::Accepted) };
        let ctype = resp.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if ctype.starts_with("text/event-stream") {
            let msg = self.read_stream(t, what, &headers, resp, id, legacy).await?;
            return Ok(Reply::Rpc { msg, session });
        }
        let bytes = resp.bytes().await.map_err(|e| transport_error(what, e))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(HostError::failed(format!("{what}: MCP server returned an empty response (HTTP {status})")));
        }
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|e| HostError::failed(format!("{what}: MCP response is not JSON ({e}): {}", excerpt(&bytes))))?;
        let msg = messages(v)
            .into_iter()
            .find(|m| is_response_to(m, id))
            .ok_or_else(|| HostError::failed(format!("{what}: MCP response does not answer request {id}")))?;
        Ok(Reply::Rpc { msg, session })
    }

    /// Read a request-scoped SSE stream until the response to `id`.
    async fn read_stream(
        &self,
        t: &McpTool,
        what: &str,
        headers: &HeaderMap,
        resp: reqwest::Response,
        id: u64,
        legacy: bool,
    ) -> Result<Value, HostError> {
        let mut events = resp.bytes_stream().eventsource();
        while let Some(ev) = events.next().await {
            let ev = ev.map_err(|e| HostError::failed(format!("{what}: MCP event stream: {e}")))?;
            if ev.data.trim().is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&ev.data) else {
                tracing::debug!(tool = %t.tool, data = %excerpt(ev.data.as_bytes()), "ignoring non-JSON MCP event");
                continue;
            };
            for m in messages(v) {
                if is_response_to(&m, id) {
                    return Ok(m);
                }
                if m.get("method").is_some() && m.get("id").is_some() {
                    // A server-to-client request (legacy only; we declare no
                    // capabilities, so only `ping` is expected).
                    if legacy {
                        self.answer_server_request(t, headers, &m).await;
                    }
                }
                // Notifications (progress, logging) are ignored.
            }
        }
        Err(HostError::failed(format!("{what}: MCP event stream ended before the response")))
    }

    async fn answer_server_request(&self, t: &McpTool, headers: &HeaderMap, req: &Value) {
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let reply = if req.get("method").and_then(Value::as_str) == Some("ping") {
            json!({ "jsonrpc": "2.0", "id": id, "result": {} })
        } else {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": ERR_METHOD_NOT_FOUND, "message": "Method not found" } })
        };
        let sent = self.http.post(t.endpoint.clone()).headers(headers.clone()).json(&reply).send().await;
        if let Err(e) = sent {
            tracing::debug!(tool = %t.tool, error = %e.without_url(), "could not answer an MCP server request");
        }
    }
}

/// Sends `notifications/cancelled` for a legacy request if dropped while armed.
struct CancelNotice {
    armed: Option<(reqwest::Client, Url, HeaderMap, u64)>,
}

impl CancelNotice {
    fn new(http: reqwest::Client, url: Url, headers: HeaderMap, id: u64) -> Self {
        CancelNotice { armed: Some((http, url, headers, id)) }
    }
    fn disarm(&mut self) {
        self.armed = None;
    }
}

impl Drop for CancelNotice {
    fn drop(&mut self) {
        let Some((http, url, headers, id)) = self.armed.take() else { return };
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            let note = json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": id, "reason": "cancelled by the caller" },
            });
            let _ = http.post(url).headers(headers).json(&note).timeout(Duration::from_secs(5)).send().await;
        });
    }
}

pub(crate) fn client_info() -> Value {
    json!({ "name": "agenz", "version": env!("CARGO_PKG_VERSION") })
}

pub(crate) fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": client_info(),
    })
}

/// A JSON-RPC payload as a list of messages (batches are arrays).
pub(crate) fn messages(v: Value) -> Vec<Value> {
    match v {
        Value::Array(items) => items,
        v => vec![v],
    }
}

fn is_response_to(m: &Value, id: u64) -> bool {
    m.get("method").is_none()
        && (m.get("result").is_some() || m.get("error").is_some())
        && match m.get("id") {
            Some(Value::Number(n)) => n.as_u64() == Some(id),
            Some(Value::String(s)) => s == &id.to_string(),
            _ => false,
        }
}

pub(crate) fn rpc_error_code(err: &Value) -> Option<i64> {
    err.get("code").and_then(Value::as_i64)
}

pub(crate) fn rpc_error_text(err: &Value) -> String {
    let code = rpc_error_code(err).map(|c| c.to_string()).unwrap_or_else(|| "?".into());
    let message = err.get("message").and_then(Value::as_str).unwrap_or("(no message)");
    format!("{message} (code {code})")
}

/// Decide what a modern request's reply means.
fn classify_modern(what: &str, reply: Reply, probing: bool) -> Result<Modern, HostError> {
    match reply {
        Reply::Rpc { msg, .. } => {
            if let Some(err) = msg.get("error") {
                match rpc_error_code(err) {
                    Some(ERR_HEADER_MISMATCH) => return Ok(Modern::HeaderMismatch(rpc_error_text(err))),
                    Some(ERR_UNSUPPORTED_VERSION) => return version_fallback(what, err),
                    Some(ERR_MISSING_CAPABILITY) => return Err(missing_capability(what, err)),
                    // Some legacy servers answer an uninitialized call with HTTP 200 and
                    // a session error.
                    Some(-32600 | -32000) if probing && mentions_session(err) => {
                        return Ok(Modern::Legacy(rpc_error_text(err)));
                    }
                    _ => {}
                }
            }
            Ok(Modern::Rpc(msg))
        }
        Reply::Status { status, body } => {
            let err = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v.get("error").cloned());
            if let Some(err) = &err {
                match rpc_error_code(err) {
                    Some(ERR_HEADER_MISMATCH) => return Ok(Modern::HeaderMismatch(rpc_error_text(err))),
                    Some(ERR_UNSUPPORTED_VERSION) => return version_fallback(what, err),
                    Some(ERR_MISSING_CAPABILITY) => return Err(missing_capability(what, err)),
                    // The server understood the call and rejected it (unknown tool,
                    // invalid arguments): report that, do not switch eras.
                    Some(-32602 | -32601) => return Ok(Modern::Rpc(json!({ "error": err }))),
                    // A server already known to be modern: a plain request error.
                    _ if !probing && !mentions_session(err) => return Ok(Modern::Rpc(json!({ "error": err }))),
                    _ => {}
                }
            }
            match status {
                // Not a modern error: a legacy server refusing a call without a session
                // (or without a supported MCP-Protocol-Version).
                StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND => {
                    Ok(Modern::Legacy(format!("HTTP {status}: {}", excerpt(&body))))
                }
                _ => Err(status_error(what, status, &body)),
            }
        }
        Reply::Accepted => Err(HostError::failed(format!("{what}: MCP server returned no response"))),
    }
}

fn mentions_session(err: &Value) -> bool {
    let m = err.get("message").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    m.contains("session") || m.contains("initializ")
}

fn missing_capability(what: &str, err: &Value) -> HostError {
    HostError::failed(format!(
        "{what}: MCP server requires a client capability Agenz does not offer: {}",
        rpc_error_text(err)
    ))
}

/// `-32022`: fall back to the legacy flow if the server lists a legacy version.
fn version_fallback(what: &str, err: &Value) -> Result<Modern, HostError> {
    let supported: Vec<String> = err
        .pointer("/data/supported")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    if supported.iter().any(|v| LEGACY_VERSIONS.contains(&v.as_str())) {
        return Ok(Modern::Legacy(rpc_error_text(err)));
    }
    Err(HostError::failed(format!(
        "{what}: MCP server supports protocol versions [{}], none of which this client speaks",
        supported.join(", ")
    )))
}

/// Map a `tools/call` response to the tool output.
///
/// `structuredContent` wins; else a single text block is parsed as JSON when it is
/// JSON and returned as a string otherwise; several text blocks are joined; content
/// without text is returned as is. `isError: true` is a failure.
pub(crate) fn tool_result(what: &str, msg: Value) -> Result<Value, HostError> {
    if let Some(err) = msg.get("error") {
        return Err(HostError::failed(format!("{what}: MCP error: {}", rpc_error_text(err))));
    }
    let Some(Value::Object(mut result)) = msg.get("result").cloned() else {
        return Err(HostError::failed(format!("{what}: MCP response has no result")));
    };
    if result.get("resultType").and_then(Value::as_str) == Some("input_required") {
        return Err(HostError::failed(format!(
            "{what}: MCP server asked for client input (elicitation or sampling), which Agenz does not provide"
        )));
    }
    let content = match result.remove("content") {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    let texts: Vec<&str> = content
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let detail = if texts.is_empty() { Value::Array(content.clone()).to_string() } else { texts.join("\n") };
        return Err(HostError::failed(format!("{what}: {detail}")));
    }
    if let Some(sc) = result.remove("structuredContent")
        && !sc.is_null()
    {
        return Ok(sc);
    }
    if content.len() == 1 && texts.len() == 1 {
        let text = texts[0];
        return Ok(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())));
    }
    if !texts.is_empty() {
        return Ok(Value::String(texts.join("\n")));
    }
    if content.is_empty() {
        return Ok(Value::Null);
    }
    Ok(Value::Array(content))
}

/// Header values that are not plain printable ASCII use `=?base64?<b64 of UTF-8>?=`.
fn encode_header_value(s: &str) -> String {
    let plain = s.bytes().all(|b| (0x20..0x7f).contains(&b)) && s.trim() == s;
    if plain { s.to_string() } else { format!("=?base64?{}?=", base64(s.as_bytes())) }
}

fn primitive_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::empty(b"", "")]
    #[case::one_byte_two_pads(b"f", "Zg==")]
    #[case::two_bytes_one_pad(b"fo", "Zm8=")]
    #[case::three_bytes_no_pad(b"foo", "Zm9v")]
    #[case::two_groups(b"foobar", "Zm9vYmFy")]
    fn base64_matches_rfc4648(#[case] bytes: &[u8], #[case] expected: &str) {
        assert_eq!(base64(bytes), expected);
    }

    #[rstest]
    #[case::plain_ascii_unchanged("search", "search".to_string())]
    #[case::non_ascii_is_base64_encoded("café", format!("=?base64?{}?=", base64("café".as_bytes())))]
    fn header_values(#[case] value: &str, #[case] expected: String) {
        assert_eq!(encode_header_value(value), expected);
    }

    /// `result` in a JSON-RPC response for tool `t`.
    fn ok(result: Value) -> Result<Value, HostError> {
        tool_result("t", json!({ "jsonrpc": "2.0", "id": 1, "result": result }))
    }

    #[rstest]
    #[case::structured_content_wins(
        json!({ "content": [{"type": "text", "text": "{}"}], "structuredContent": {"a": 1} }),
        json!({"a": 1})
    )]
    #[case::single_json_text_is_parsed(json!({ "content": [{"type": "text", "text": "{\"b\": 2}"}] }), json!({"b": 2}))]
    #[case::single_plain_text(json!({ "content": [{"type": "text", "text": "plain"}] }), json!("plain"))]
    #[case::texts_are_joined(
        json!({ "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}] }),
        json!("a\nb")
    )]
    #[case::no_content_is_null(json!({ "content": [] }), Value::Null)]
    #[case::non_text_content_kept(
        json!({ "content": [{"type": "image", "data": "AA==", "mimeType": "image/png"}] }),
        json!([{"type": "image", "data": "AA==", "mimeType": "image/png"}])
    )]
    fn result_mapping(#[case] result: Value, #[case] expected: Value) {
        assert_eq!(ok(result).unwrap(), expected);
    }

    #[test]
    fn result_errors() {
        let err = ok(json!({ "content": [{"type": "text", "text": "boom"}], "isError": true })).unwrap_err();
        assert_eq!(err, HostError::failed("t: boom"));
        assert!(ok(json!({ "resultType": "input_required", "inputRequests": {} })).is_err());
        let rpc_err = tool_result(
            "t",
            json!({ "jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "Unknown tool"} }),
        );
        assert!(matches!(rpc_err, Err(HostError::Failed { message }) if message.contains("Unknown tool")));
    }
}
