//! `PyHost`: the `Host` implementation backed by a table of Python callables.
//!
//! The facade calls `registry()` when the agent is built, so registration is checked
//! against whatever is in the table at that moment (D-20: when the agent is sealed).
//! Each run binds the asyncio event loop (and contextvars) of the coroutine that started
//! it; callbacks of that run that return awaitables are scheduled on that loop.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use agenz::model::{
    AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, Program, RecordTy, RunId, StatePatch, Ty, Value,
};
use agenz::ports::{Cx, Host, HumanReply, Registry, StateView, ToolSignature, async_trait};
use pyo3::prelude::*;
use pyo3_async_runtimes::TaskLocals;

use crate::Defer;
use crate::channel::PyChannel;
use crate::context::CallContext;
use crate::invoke::{Args, CallError, Callback, RaisedKind, call};

/// What `inspect.signature` says about a tool function.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToolSig {
    /// Parameters that can be passed by keyword.
    pub params: Vec<String>,
    /// Of those, the ones without a default.
    pub required: Vec<String>,
    /// Positional-only parameters without a default (tool input is passed by keyword).
    pub positional_only: Vec<String>,
    /// Whether it takes `**kwargs`.
    pub var_kw: bool,
    /// Whether it takes the call context as `ctx` (not part of `params`).
    pub ctx: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Tool,
    Handler,
    /// Answers the asks to one person (`caller`, or a name under `humans:`).
    Ask,
    Llm,
    /// A channel plugin: asks the people declared with `humans.<name>.<kind>`.
    Channel,
}

impl Kind {
    pub fn noun(self) -> &'static str {
        match self {
            Kind::Tool => "tool",
            Kind::Handler => "handler",
            Kind::Ask => "ask handler",
            Kind::Llm => "custom adapter",
            Kind::Channel => "channel",
        }
    }
}

/// A registered callable; `ctx`: pass the call context as the keyword argument `ctx`.
struct Entry {
    func: Arc<Py<PyAny>>,
    ctx: bool,
}

/// A channel plugin: how to ask, and how to check a person's config (optional).
struct ChannelEntry {
    ask: Entry,
    check: Option<Arc<Py<PyAny>>>,
}

#[derive(Default)]
struct Table {
    tools: HashMap<String, (Entry, Option<ToolSig>)>,
    handlers: HashMap<String, Entry>,
    /// By the name of the person asked.
    humans: HashMap<String, Entry>,
    llms: HashMap<String, Entry>,
    /// Channel plugins by kind.
    channels: HashMap<String, ChannelEntry>,
}

#[derive(Default)]
pub(crate) struct PyHost {
    table: RwLock<Table>,
    /// Event loops by run id: of runs executing in this process (`run`, `resume`,
    /// `stream`), and of store-only calls (`get`, `wait`, `cancel`), which only a host
    /// checkpoint store uses. A run can be bound more than once at a time (e.g. a
    /// `resume` racing a running run); the newest binding wins.
    loops: Mutex<HashMap<RunId, Vec<Bound_>>>,
    next: AtomicU64,
    /// Bumped by every registration, so sealing can tell the table changed under it.
    version: AtomicU64,
}

struct Bound_ {
    id: u64,
    locals: TaskLocals,
    /// Callbacks of the run use only run bindings; store calls use any.
    run: bool,
}

/// Unbinds a run's event loop when dropped.
pub(crate) struct LoopBinding {
    host: Arc<PyHost>,
    run_id: RunId,
    id: u64,
}

impl Drop for LoopBinding {
    fn drop(&mut self) {
        if let Ok(mut m) = self.host.loops.lock()
            && let Some(v) = m.get_mut(&self.run_id)
        {
            v.retain(|b| b.id != self.id);
            if v.is_empty() {
                m.remove(&self.run_id);
            }
        }
    }
}

impl PyHost {
    pub fn register(&self, kind: Kind, name: String, func: Py<PyAny>, ctx: bool, sig: Option<ToolSig>) {
        let f = Entry { func: Arc::new(func), ctx };
        let mut t = self.table.write().unwrap_or_else(|e| e.into_inner());
        self.version.fetch_add(1, Ordering::Relaxed);
        match kind {
            Kind::Tool => {
                t.tools.insert(name, (f, sig));
            }
            Kind::Handler => {
                t.handlers.insert(name, f);
            }
            Kind::Ask => {
                t.humans.insert(name, f);
            }
            Kind::Llm => {
                t.llms.insert(name, f);
            }
            Kind::Channel => {
                t.channels.insert(name, ChannelEntry { ask: f, check: None });
            }
        }
    }

    /// Register the channel plugin for `kind` (replacing an earlier one): `ask(person,
    /// request)`, and `check(person)` run once per person of that kind when sealing.
    pub fn register_channel(&self, kind: String, ask: Py<PyAny>, ctx: bool, check: Option<Py<PyAny>>) {
        let mut t = self.table.write().unwrap_or_else(|e| e.into_inner());
        self.version.fetch_add(1, Ordering::Relaxed);
        t.channels.insert(kind, ChannelEntry { ask: Entry { func: Arc::new(ask), ctx }, check: check.map(Arc::new) });
    }

    /// Changes whenever something is registered.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    /// One [`PyChannel`] per registered kind, to hand to the facade.
    pub fn channels(self: &Arc<Self>) -> Vec<PyChannel> {
        let t = self.table.read().unwrap_or_else(|e| e.into_inner());
        let mut kinds: Vec<&String> = t.channels.keys().collect();
        kinds.sort();
        kinds
            .into_iter()
            .map(|k| {
                let c = &t.channels[k];
                let ask = Callback { func: c.ask.func.clone(), ctx: c.ask.ctx };
                PyChannel::new(k.clone(), ask, c.check.clone(), self.clone())
            })
            .collect()
    }

    fn get(&self, kind: Kind, name: &str) -> Option<Callback> {
        let t = self.table.read().unwrap_or_else(|e| e.into_inner());
        let e = match kind {
            Kind::Tool => t.tools.get(name).map(|(e, _)| e),
            Kind::Handler => t.handlers.get(name),
            Kind::Ask => t.humans.get(name),
            Kind::Llm => t.llms.get(name),
            Kind::Channel => t.channels.get(name).map(|c| &c.ask),
        }?;
        Some(Callback { func: e.func.clone(), ctx: e.ctx })
    }

    /// Bind `run_id` to the event loop of the coroutine starting or resuming it
    /// (`run: true`), or reading it from the store (`run: false`).
    pub fn bind(self: &Arc<Self>, run_id: RunId, locals: TaskLocals, run: bool) -> LoopBinding {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut m) = self.loops.lock() {
            m.entry(run_id).or_default().push(Bound_ { id, locals, run });
        }
        LoopBinding { host: self.clone(), run_id, id }
    }

    /// The loop host callbacks of this run are scheduled on.
    pub fn locals(&self, run_id: RunId) -> Option<TaskLocals> {
        let m = self.loops.lock().ok()?;
        m.get(&run_id).and_then(|v| v.iter().rev().find(|b| b.run)).map(|b| b.locals.clone())
    }

    /// The loop for a host checkpoint store call about `run_id` (any binding of the run,
    /// else the newest binding of any run).
    pub fn store_locals(&self, run_id: Option<RunId>) -> Option<TaskLocals> {
        let m = self.loops.lock().ok()?;
        if let Some(b) = run_id.and_then(|r| m.get(&r)).and_then(|v| v.last()) {
            return Some(b.locals.clone());
        }
        m.values().filter_map(|v| v.last()).max_by_key(|b| b.id).map(|b| b.locals.clone())
    }

    /// Registered tools whose Python signature cannot accept their contract's input.
    pub fn signature_conflicts(&self, p: &Program) -> Vec<String> {
        let t = self.table.read().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<&String> = t.tools.keys().collect();
        names.sort();
        let mut out = vec![];
        for name in names {
            let (_, Some(sig)) = &t.tools[name] else { continue };
            let Some(contract) = p.tools.get(name.as_str()) else { continue };
            let Some(record) = p.types.record_of(&contract.input) else { continue };
            out.extend(tool_conflicts(name, sig, record));
        }
        out
    }
}

/// Why a function with signature `sig` cannot take a tool input of type `record` as
/// keyword arguments (empty when it can).
pub(crate) fn tool_conflicts(name: &str, sig: &ToolSig, record: &RecordTy) -> Vec<String> {
    let mut out = vec![];
    for f in &sig.positional_only {
        out.push(format!("{name}: parameter `{f}` is positional-only, but tool input is passed by keyword"));
    }
    for field in record.fields.keys() {
        if sig.ctx && field == "ctx" {
            out.push(format!("{name}: input field `ctx` clashes with the call-context parameter `ctx`"));
        } else if !sig.var_kw && !sig.params.iter().any(|p| p == field) {
            out.push(format!("{name}: input field `{field}` has no parameter (and there is no **kwargs)"));
        }
    }
    for param in &sig.required {
        match record.fields.get(param) {
            None => out.push(format!("{name}: parameter `{param}` is not an input field of the contract")),
            Some(Ty::Optional(_)) => {
                out.push(format!("{name}: parameter `{param}` has no default, but input field `{param}` is optional"))
            }
            Some(_) => {}
        }
    }
    out
}

fn to_json(v: &Bound<'_, PyAny>) -> Result<Value, String> {
    pythonize::depythonize::<Value>(v).map_err(|e| format!("a value that is not JSON: {e}"))
}

fn to_patch(v: &Bound<'_, PyAny>) -> Result<StatePatch, String> {
    StatePatch::from_value(to_json(v)?)
}

pub(crate) fn to_reply(v: &Bound<'_, PyAny>) -> Result<HumanReply, String> {
    let py = v.py();
    if v.is_instance_of::<Defer>() || v.is(py.get_type::<Defer>().as_any()) {
        return Ok(HumanReply::Defer);
    }
    to_json(v).map(HumanReply::Answer)
}

fn to_chat(v: &Bound<'_, PyAny>) -> Result<ChatResponse, String> {
    pythonize::depythonize::<ChatResponse>(v).map_err(|e| format!("not a chat response: {e}"))
}

pub(crate) fn host_error(kind: Kind, name: &str, e: CallError) -> HostError {
    match e {
        CallError::Cancelled => HostError::Cancelled,
        CallError::Raised(r) => HostError::Failed { message: r.message },
        CallError::Invalid(m) => HostError::Failed { message: format!("{} `{name}` returned {m}", kind.noun()) },
        CallError::Internal(m) => HostError::Failed { message: format!("{} `{name}`: {m}", kind.noun()) },
    }
}

fn gateway_error(name: &str, e: CallError) -> GatewayError {
    match e {
        CallError::Cancelled => GatewayError::Cancelled,
        CallError::Raised(r) => match (r.status, r.kind) {
            (Some(s), _) => GatewayError::from_status(s, None, r.message),
            (None, RaisedKind::Timeout) => GatewayError::Timeout,
            (None, RaisedKind::Connection) => GatewayError::Connection(r.message),
            (None, RaisedKind::Other) => GatewayError::Server { status: 500, retry_after: None, message: r.message },
        },
        CallError::Invalid(m) => GatewayError::Decode(format!("custom adapter `{name}` returned {m}")),
        CallError::Internal(m) => GatewayError::Config(format!("custom adapter `{name}`: {m}")),
    }
}

fn not_registered(kind: Kind, name: &str) -> HostError {
    HostError::NotRegistered { what: kind.noun().into(), name: name.into() }
}

fn sorted(m: &HashMap<String, Entry>) -> Vec<String> {
    let mut v: Vec<String> = m.keys().cloned().collect();
    v.sort();
    v
}

#[async_trait]
impl Host for PyHost {
    fn registry(&self) -> Registry {
        let t = self.table.read().unwrap_or_else(|e| e.into_inner());
        let mut tools: Vec<ToolSignature> = t
            .tools
            .iter()
            .map(|(n, (_, sig))| ToolSignature { name: n.clone(), params: sig.as_ref().map(|s| s.params.clone()) })
            .collect();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Registry { tools, handlers: sorted(&t.handlers), humans: sorted(&t.humans), adapters: sorted(&t.llms) }
    }

    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        let f = self.get(Kind::Tool, name).ok_or_else(|| not_registered(Kind::Tool, name))?;
        let context = Some(CallContext::new(Kind::Tool, name, cx));
        call(f, Args::Splat(input), self.locals(cx.run_id), context, to_json)
            .await
            .map_err(|e| host_error(Kind::Tool, name, e))
    }

    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError> {
        let f = self.get(Kind::Handler, handler).ok_or_else(|| not_registered(Kind::Handler, handler))?;
        let arg = serde_json::to_value(&view).map_err(|e| HostError::failed(e.to_string()))?;
        let context = Some(CallContext::new(Kind::Handler, handler, cx));
        call(f, Args::One(arg), self.locals(cx.run_id), context, to_patch)
            .await
            .map_err(|e| host_error(Kind::Handler, handler, e))
    }

    /// Calls the ask handler registered for the person asked (`request.to`); with none,
    /// the run pauses until `resume` brings the answer.
    async fn ask_human(&self, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        let to = request.to.as_str();
        let Some(f) = self.get(Kind::Ask, to) else { return Ok(HumanReply::Defer) };
        let arg = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        let context = Some(CallContext::new(Kind::Ask, to, cx));
        call(f, Args::One(arg), self.locals(cx.run_id), context, to_reply)
            .await
            .map_err(|e| host_error(Kind::Ask, to, e))
    }

    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        let Some(f) = self.get(Kind::Llm, handler) else {
            return Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered")));
        };
        let arg = serde_json::to_value(&request).map_err(|e| GatewayError::Decode(e.to_string()))?;
        let context = Some(CallContext::new(Kind::Llm, handler, cx));
        call(f, Args::One(arg), self.locals(cx.run_id), context, to_chat).await.map_err(|e| gateway_error(handler, e))
    }
}

#[cfg(test)]
mod tests {
    use agenz::model::{ErrorKind, RunError};
    use rstest::rstest;

    use super::*;
    use crate::invoke::Raised;

    fn record(fields: &[(&str, bool)]) -> RecordTy {
        RecordTy::new(
            fields
                .iter()
                .map(|(n, optional)| {
                    let ty = if *optional { Ty::Optional(Box::new(Ty::String)) } else { Ty::String };
                    (n.to_string(), ty)
                })
                .collect(),
        )
    }

    fn sig(params: &[&str], required: &[&str], positional_only: &[&str], var_kw: bool) -> ToolSig {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect();
        ToolSig { params: v(params), required: v(required), positional_only: v(positional_only), var_kw, ctx: false }
    }

    fn with_ctx(s: ToolSig) -> ToolSig {
        ToolSig { ctx: true, ..s }
    }

    const REQ_A_OPT_B: &[(&str, bool)] = &[("a", false), ("b", true)];
    const REQ_A_REQ_B: &[(&str, bool)] = &[("a", false), ("b", false)];
    const REQ_A_CTX: &[(&str, bool)] = &[("a", false), ("ctx", false)];

    #[rstest]
    #[case::exact(REQ_A_REQ_B, sig(&["a", "b"], &["a", "b"], &[], false), &[])]
    #[case::default_for_optional_field(REQ_A_OPT_B, sig(&["a", "b"], &["a"], &[], false), &[])]
    #[case::var_kw_covers_fields(REQ_A_OPT_B, sig(&["a"], &["a"], &[], true), &[])]
    #[case::extra_param_with_default(REQ_A_OPT_B, sig(&["a", "b", "c"], &["a"], &[], false), &[])]
    #[case::missing_field_param(REQ_A_OPT_B, sig(&["a"], &["a"], &[], false), &["`b` has no parameter"])]
    #[case::extra_required_param(REQ_A_OPT_B, sig(&["a", "b", "c"], &["a", "c"], &[], false), &["`c` is not an input field"])]
    #[case::required_but_optional_field(REQ_A_OPT_B, sig(&["a", "b"], &["a", "b"], &[], false), &["`b` has no default"])]
    #[case::takes_ctx(REQ_A_OPT_B, with_ctx(sig(&["a", "b"], &["a"], &[], false)), &[])]
    #[case::ctx_field_without_ctx_param(REQ_A_CTX, sig(&["a", "ctx"], &["a", "ctx"], &[], false), &[])]
    #[case::ctx_field_clashes(REQ_A_CTX, with_ctx(sig(&["a"], &["a"], &[], false)), &["`ctx` clashes"])]
    #[case::ctx_field_clashes_var_kw(REQ_A_CTX, with_ctx(sig(&["a"], &["a"], &[], true)), &["`ctx` clashes"])]
    #[case::positional_only(REQ_A_OPT_B, sig(&["b"], &[], &["a"], false), &["positional-only", "`a` has no parameter"])]
    fn signature_conflicts(#[case] fields: &[(&str, bool)], #[case] s: ToolSig, #[case] expect: &[&str]) {
        let got = tool_conflicts("t", &s, &record(fields));
        assert_eq!(got.len(), expect.len(), "{got:?}");
        for e in expect {
            assert!(got.iter().any(|g| g.contains(e)), "{e:?} not in {got:?}");
        }
    }

    fn raised(kind: RaisedKind, status: Option<u16>) -> CallError {
        CallError::Raised(Raised { message: "ValueError: boom".into(), kind, status })
    }

    #[rstest]
    #[case::cancelled(CallError::Cancelled, ErrorKind::Cancelled, "cancelled")]
    #[case::raised(raised(RaisedKind::Other, None), ErrorKind::Host, "ValueError: boom")]
    #[case::raised_timeout_is_still_a_failure(raised(RaisedKind::Timeout, None), ErrorKind::Host, "ValueError")]
    #[case::invalid(CallError::Invalid("a value that is not JSON".into()), ErrorKind::Host, "tool `t` returned a value")]
    #[case::internal(CallError::Internal("no loop".into()), ErrorKind::Host, "tool `t`: no loop")]
    fn host_errors(#[case] e: CallError, #[case] kind: ErrorKind, #[case] message: &str) {
        let r: RunError = host_error(Kind::Tool, "t", e).into();
        assert_eq!(r.kind, kind);
        assert!(r.message.contains(message), "{}", r.message);
    }

    #[rstest]
    #[case::cancelled(CallError::Cancelled, false, "cancelled")]
    #[case::other(raised(RaisedKind::Other, None), true, "server error 500")]
    #[case::timeout(raised(RaisedKind::Timeout, None), true, "timed out")]
    #[case::connection(raised(RaisedKind::Connection, None), true, "connection error")]
    #[case::status_429(raised(RaisedKind::Other, Some(429)), true, "rate limited")]
    #[case::status_401(raised(RaisedKind::Other, Some(401)), false, "rejected 401")]
    #[case::status_wins(raised(RaisedKind::Timeout, Some(400)), false, "rejected 400")]
    #[case::bad_reply(CallError::Invalid("not a chat response".into()), false, "could not decode")]
    #[case::internal(CallError::Internal("no loop".into()), false, "configuration")]
    fn gateway_errors(#[case] e: CallError, #[case] retryable: bool, #[case] message: &str) {
        let g = gateway_error("proxy", e);
        assert_eq!(g.retryable(), retryable, "{g}");
        assert!(g.to_string().contains(message), "{g}");
    }
}
