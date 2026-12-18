//! MCP servers started locally (`mcp: { command: [...], tool }`), over stdio:
//! newline-delimited JSON-RPC on the program's stdin and stdout.
//!
//! One process per server command per agent: started on the first call, shared by every
//! tool that names the same command, and reused. Calls run concurrently, matched to
//! responses by id. When the process exits, pending calls fail with the end of its
//! stderr, and the next call starts it again. Dropping the server kills the process.
//!
//! The handshake is the legacy `initialize` (requesting 2025-11-25) and
//! `notifications/initialized`. A server that answers `initialize` with "method not
//! found" or "unsupported version", or reports the 2026-07-28 revision, is spoken to in
//! that revision: no handshake, the version in each request's `_meta`. Abandoned calls
//! (timeout, cancellation) send `notifications/cancelled`. Server pings are answered;
//! other server requests get "method not found" (Agenz offers no client capabilities).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{HostError, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::oneshot;

use crate::command::{CommandSpec, EnvLookup};
use crate::mcp::{
    ERR_METHOD_NOT_FOUND, ERR_UNSUPPORTED_VERSION, LEGACY_VERSION, LEGACY_VERSIONS, MODERN_VERSION, client_info,
    messages, modern_meta, rpc_error_code, rpc_error_text, tool_result,
};

/// Lines of stderr kept for error messages.
const STDERR_LINES: usize = 20;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
type Stdin = Arc<tokio::sync::Mutex<ChildStdin>>;

/// One MCP server program, started on demand.
pub(crate) struct StdioServer {
    spec: CommandSpec,
    env: EnvLookup,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
    ids: AtomicU64,
}

impl std::fmt::Debug for StdioServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioServer").field("program", &self.spec.program).finish_non_exhaustive()
    }
}

/// A running server process.
struct Conn {
    /// Held so the process lives as long as the connection; killed on drop.
    _child: Child,
    stdin: Stdin,
    pending: Pending,
    /// Set when stdout closed: the process is gone.
    closed: Arc<AtomicBool>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Becomes `true` when stderr is read to its end.
    stderr_done: tokio::sync::watch::Receiver<bool>,
    /// Speaks the 2026-07-28 revision (no handshake, `_meta` in requests).
    modern: AtomicBool,
    label: String,
}

impl Conn {
    async fn send(&self, msg: &Value, what: &str) -> Result<(), HostError> {
        match write_line(&self.stdin, msg).await {
            Ok(()) => Ok(()),
            Err(e) => Err(self.gone(what, &format!("could not be written to ({e})")).await),
        }
    }

    /// The error for a process that went away, with the end of its stderr (read to its
    /// end, if that comes soon).
    async fn gone(&self, what: &str, how: &str) -> HostError {
        let mut done = self.stderr_done.clone();
        let _ = tokio::time::timeout(Duration::from_millis(500), done.wait_for(|d| *d)).await;
        let tail: Vec<String> = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
        let mut msg = format!("{what}: MCP server `{}` {how}", self.label);
        if !tail.is_empty() {
            msg.push_str(": ");
            msg.push_str(&tail.join("\n"));
        }
        HostError::failed(msg)
    }
}

async fn write_line(stdin: &Stdin, msg: &Value) -> std::io::Result<()> {
    // serde_json escapes newlines inside strings: one message is one line.
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    let mut w = stdin.lock().await;
    w.write_all(&line).await?;
    w.flush().await
}

/// Removes a pending request, and tells the server it was cancelled, if dropped while
/// armed (the call timed out or was cancelled).
struct InFlight {
    conn: Arc<Conn>,
    id: u64,
    notify: bool,
    armed: bool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        if !self.notify || self.conn.closed.load(Ordering::SeqCst) {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let stdin = self.conn.stdin.clone();
        let note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": self.id, "reason": "cancelled by the caller" },
        });
        rt.spawn(async move {
            let _ = write_line(&stdin, &note).await;
        });
    }
}

impl StdioServer {
    pub fn new(spec: CommandSpec, env: EnvLookup) -> Self {
        StdioServer { spec, env, conn: tokio::sync::Mutex::new(None), ids: AtomicU64::new(1) }
    }

    /// Call `tool` with `args` (an object). `what` names the tool in error messages.
    /// Bounded by the caller: dropping the future abandons the call.
    pub async fn call(&self, tool: &str, args: Value, what: &str) -> Result<Value, HostError> {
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
        let conn = self.connection(what).await?;
        let mut params = json!({ "name": tool, "arguments": args });
        if conn.modern.load(Ordering::SeqCst) {
            params["_meta"] = modern_meta();
        }
        let msg = self.request(&conn, "tools/call", params, true, what).await?;
        tool_result(what, msg)
    }

    /// The running process, started (and initialized) if there is none.
    async fn connection(&self, what: &str) -> Result<Arc<Conn>, HostError> {
        let mut slot = self.conn.lock().await;
        if let Some(c) = slot.as_ref()
            && !c.closed.load(Ordering::SeqCst)
        {
            return Ok(c.clone());
        }
        *slot = None;
        let conn = Arc::new(self.start(what)?);
        self.initialize(&conn, what).await?;
        *slot = Some(conn.clone());
        Ok(conn)
    }

    fn start(&self, what: &str) -> Result<Conn, HostError> {
        let label = self.spec.label();
        let mut child = self.spec.command(&self.env).spawn().map_err(|e| {
            HostError::failed(format!("{what}: cannot start MCP server `{}`: {e}", self.spec.program.display()))
        })?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(HostError::failed(format!("{what}: no pipes to MCP server `{label}`")));
        };
        tracing::debug!(server = %label, pid = child.id(), "started MCP server");
        let stdin: Stdin = Arc::new(tokio::sync::Mutex::new(stdin));
        let pending: Pending = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();

        // stderr: kept for error messages, and logged.
        let (t, l) = (tail.clone(), label.clone());
        let (done_tx, stderr_done) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(server = %l, "{line}");
                let mut t = t.lock().unwrap_or_else(|e| e.into_inner());
                if t.len() == STDERR_LINES {
                    t.pop_front();
                }
                t.push_back(line);
            }
            let _ = done_tx.send(true);
        });

        // stdout: responses to our requests, and the server's own requests.
        let (p, c, w, l) = (pending.clone(), closed.clone(), stdin.clone(), label.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    tracing::debug!(server = %l, line = %line, "ignoring a line that is not JSON");
                    continue;
                };
                for m in messages(v) {
                    dispatch(&p, &w, &l, m).await;
                }
            }
            c.store(true, Ordering::SeqCst);
            // Dropping the senders fails every pending call.
            p.lock().unwrap_or_else(|e| e.into_inner()).clear();
            tracing::debug!(server = %l, "MCP server closed its output");
        });

        Ok(Conn {
            _child: child,
            stdin,
            pending,
            closed,
            stderr: tail,
            stderr_done,
            modern: AtomicBool::new(false),
            label,
        })
    }

    /// `initialize` + `notifications/initialized`, or the modern revision.
    async fn initialize(&self, conn: &Arc<Conn>, what: &str) -> Result<(), HostError> {
        let params = json!({ "protocolVersion": LEGACY_VERSION, "capabilities": {}, "clientInfo": client_info() });
        let msg = self.request(conn, "initialize", params, false, what).await?;
        if let Some(err) = msg.get("error") {
            return match rpc_error_code(err) {
                Some(ERR_METHOD_NOT_FOUND | ERR_UNSUPPORTED_VERSION) => {
                    conn.modern.store(true, Ordering::SeqCst);
                    Ok(())
                }
                _ => Err(HostError::failed(format!("{what}: MCP initialize failed: {}", rpc_error_text(err)))),
            };
        }
        let version = msg.pointer("/result/protocolVersion").and_then(Value::as_str).unwrap_or_default();
        if version == MODERN_VERSION {
            conn.modern.store(true, Ordering::SeqCst);
            return Ok(());
        }
        if !LEGACY_VERSIONS.contains(&version) {
            return Err(HostError::failed(format!(
                "{what}: MCP server `{}` speaks protocol version `{version}`, which this client does not support",
                conn.label
            )));
        }
        conn.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), what).await?;
        tracing::debug!(server = %conn.label, %version, "MCP server initialized");
        Ok(())
    }

    /// Send a request and wait for its response (the whole JSON-RPC message).
    async fn request(
        &self,
        conn: &Arc<Conn>,
        method: &str,
        params: Value,
        notify_cancel: bool,
        what: &str,
    ) -> Result<Value, HostError> {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        conn.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let mut flight = InFlight { conn: conn.clone(), id, notify: notify_cancel, armed: true };
        if conn.closed.load(Ordering::SeqCst) {
            flight.armed = false;
            conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(conn.gone(what, "exited").await);
        }
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(e) = conn.send(&msg, what).await {
            flight.armed = false;
            conn.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(e);
        }
        let reply = rx.await;
        flight.armed = false;
        match reply {
            Ok(m) => Ok(m),
            Err(_) => Err(conn.gone(what, "exited").await),
        }
    }
}

/// Route one message from the server.
async fn dispatch(pending: &Pending, stdin: &Stdin, label: &str, m: Value) {
    let method = m.get("method").and_then(Value::as_str);
    match (method, m.get("id")) {
        // A request from the server.
        (Some(method), Some(id)) => {
            let reply = if method == "ping" {
                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
            } else {
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": ERR_METHOD_NOT_FOUND, "message": "Method not found" } })
            };
            if let Err(e) = write_line(stdin, &reply).await {
                tracing::debug!(server = %label, error = %e, "could not answer an MCP server request");
            }
        }
        // A notification (progress, logging): ignored.
        (Some(_), None) => {}
        // A response.
        (None, Some(id)) => {
            let id = match id {
                Value::Number(n) => n.as_u64(),
                Value::String(s) => s.parse().ok(),
                _ => None,
            };
            let tx = id.and_then(|id| pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id));
            match tx {
                Some(tx) => {
                    let _ = tx.send(m);
                }
                None => tracing::debug!(server = %label, "ignoring a response nobody waits for"),
            }
        }
        (None, None) => tracing::debug!(server = %label, "ignoring a message without method or id"),
    }
}
