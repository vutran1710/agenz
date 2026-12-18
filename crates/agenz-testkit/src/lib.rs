//! Fakes for every port, for tests only.
//!
//! * [`ScriptedLlm`]: an [`LlmAdapter`] answering from a queue (responses, errors,
//!   delays) and recording every request.
//! * [`FnHost`]: a [`Host`] built from closures, recording every call.
//! * [`MemStore`]: a [`CheckpointStore`] in a mutex, with compare-and-set.
//! * [`FakeClock`]: a settable [`Clock`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{
    AskRequest, Caps, ChatRequest, ChatResponse, Checkpoint, Finish, GatewayError, HostError, Message, Part, Role,
    RunId, StatePatch, StoreError, Usage, Value,
};
use agenz_ports::{
    CheckpointStore, Clock, Cx, Host, HumanReply, LlmAdapter, Registry, RunFilter, RunSummary, StateView, TokenSink,
    ToolSignature, async_trait,
};

/// One scripted reply.
#[derive(Clone, Debug)]
pub enum Reply {
    Text(String),
    Json(Value),
    ToolCalls(Vec<(String, Value)>),
    Error(GatewayError),
    /// Sleep (Tokio time) before the next reply in the queue is produced.
    Delay(Duration, Box<Reply>),
}

impl Reply {
    pub fn text(s: impl Into<String>) -> Self {
        Reply::Text(s.into())
    }
}

/// An LLM that answers from a queue and records requests.
#[derive(Default)]
pub struct ScriptedLlm {
    queue: Mutex<VecDeque<Reply>>,
    /// Per-model queues take precedence over the shared queue.
    by_model: Mutex<HashMap<String, VecDeque<Reply>>>,
    pub requests: Mutex<Vec<ChatRequest>>,
    pub caps: Mutex<Option<Caps>>,
    pub usage: Option<Usage>,
}

impl ScriptedLlm {
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(ScriptedLlm {
            queue: Mutex::new(replies.into_iter().collect()),
            usage: Some(Usage { input_tokens: 10, output_tokens: 5, cost_usd: None }),
            ..Default::default()
        })
    }
    pub fn push(&self, r: Reply) {
        self.queue.lock().unwrap().push_back(r);
    }
    pub fn push_for(&self, model: &str, r: Reply) {
        self.by_model.lock().unwrap().entry(model.to_string()).or_default().push_back(r);
    }
    pub fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    pub fn last_request(&self) -> Option<ChatRequest> {
        self.requests.lock().unwrap().last().cloned()
    }
}

#[async_trait]
impl LlmAdapter for ScriptedLlm {
    fn kind(&self) -> &str {
        "scripted"
    }
    fn caps(&self, _model: &str) -> Option<Caps> {
        Some(self.caps.lock().unwrap().unwrap_or(Caps::ALL))
    }
    async fn chat(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        self.requests.lock().unwrap().push(req.clone());
        let next = {
            let mut bm = self.by_model.lock().unwrap();
            match bm.get_mut(&req.model).and_then(VecDeque::pop_front) {
                Some(r) => Some(r),
                None => self.queue.lock().unwrap().pop_front(),
            }
        };
        let mut reply = next.unwrap_or_else(|| Reply::Error(GatewayError::Unsupported("script exhausted".into())));
        loop {
            match reply {
                Reply::Delay(d, inner) => {
                    tokio::select! {
                        _ = tokio::time::sleep(d) => {}
                        _ = cx.cancel.cancelled() => return Err(GatewayError::Cancelled),
                    }
                    reply = *inner;
                }
                Reply::Error(e) => return Err(e),
                Reply::Text(t) => {
                    if let Some(sink) = &tokens {
                        for w in t.split_inclusive(' ') {
                            sink(w);
                        }
                    }
                    return Ok(ChatResponse {
                        message: Message::assistant(t),
                        usage: self.usage.clone(),
                        finish: Finish::Stop,
                        model: Some(req.model.clone()),
                    });
                }
                Reply::Json(v) => {
                    return Ok(ChatResponse {
                        message: Message::assistant(v.to_string()),
                        usage: self.usage.clone(),
                        finish: Finish::Stop,
                        model: Some(req.model.clone()),
                    });
                }
                Reply::ToolCalls(calls) => {
                    let parts = calls
                        .into_iter()
                        .enumerate()
                        .map(|(i, (name, arguments))| Part::ToolCall { id: format!("call_{i}"), name, arguments })
                        .collect();
                    return Ok(ChatResponse {
                        message: Message { role: Role::Assistant, parts },
                        usage: self.usage.clone(),
                        finish: Finish::ToolCalls,
                        model: Some(req.model.clone()),
                    });
                }
            }
        }
    }
}

type ToolFn = Arc<dyn Fn(Value) -> Result<Value, HostError> + Send + Sync>;
type HandlerFn = Arc<dyn Fn(StateView) -> Result<StatePatch, HostError> + Send + Sync>;
type AskFn = Arc<dyn Fn(&AskRequest) -> Result<HumanReply, HostError> + Send + Sync>;

/// A recorded host call.
#[derive(Clone, Debug, PartialEq)]
pub enum HostCall {
    Tool(String, Value),
    Custom(String),
    Ask(String, AskRequest),
}

/// A host built from closures.
#[derive(Default, Clone)]
pub struct FnHost {
    tools: HashMap<String, ToolFn>,
    handlers: HashMap<String, HandlerFn>,
    humans: HashMap<String, AskFn>,
    tool_delay: HashMap<String, Duration>,
    pub calls: Arc<Mutex<Vec<HostCall>>>,
}

impl FnHost {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn tool(mut self, name: &str, f: impl Fn(Value) -> Result<Value, HostError> + Send + Sync + 'static) -> Self {
        self.tools.insert(name.into(), Arc::new(f));
        self
    }
    pub fn slow_tool(
        mut self,
        name: &str,
        delay: Duration,
        f: impl Fn(Value) -> Result<Value, HostError> + Send + Sync + 'static,
    ) -> Self {
        self.tools.insert(name.into(), Arc::new(f));
        self.tool_delay.insert(name.into(), delay);
        self
    }
    pub fn handler(
        mut self,
        name: &str,
        f: impl Fn(StateView) -> Result<StatePatch, HostError> + Send + Sync + 'static,
    ) -> Self {
        self.handlers.insert(name.into(), Arc::new(f));
        self
    }
    /// Answer `ask:<name>(...)` (`caller` for a plain `ask(...)`). Asks to anyone
    /// else defer.
    pub fn ask(
        mut self,
        name: &str,
        f: impl Fn(&AskRequest) -> Result<HumanReply, HostError> + Send + Sync + 'static,
    ) -> Self {
        self.humans.insert(name.into(), Arc::new(f));
        self
    }
    pub fn recorded(&self) -> Vec<HostCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Host for FnHost {
    fn registry(&self) -> Registry {
        Registry {
            tools: self.tools.keys().map(|n| ToolSignature { name: n.clone(), params: None }).collect(),
            handlers: self.handlers.keys().cloned().collect(),
            humans: self.humans.keys().cloned().collect(),
            adapters: vec![],
        }
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        self.calls.lock().unwrap().push(HostCall::Tool(name.into(), input.clone()));
        if let Some(d) = self.tool_delay.get(name) {
            tokio::select! {
                _ = tokio::time::sleep(*d) => {}
                _ = cx.cancel.cancelled() => return Err(HostError::Cancelled),
            }
        }
        match self.tools.get(name) {
            Some(f) => f(input),
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }
    async fn run_custom(&self, handler: &str, view: StateView, _cx: &Cx) -> Result<StatePatch, HostError> {
        self.calls.lock().unwrap().push(HostCall::Custom(handler.into()));
        match self.handlers.get(handler) {
            Some(f) => f(view),
            None => Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() }),
        }
    }
    async fn ask_human(&self, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        self.calls.lock().unwrap().push(HostCall::Ask(request.to.clone(), request.clone()));
        match self.humans.get(&request.to) {
            Some(f) => f(request),
            None => Ok(HumanReply::Defer),
        }
    }
    async fn custom_llm(&self, handler: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered")))
    }
}

/// An in-memory checkpoint store with compare-and-set.
#[derive(Default)]
pub struct MemStore {
    runs: Mutex<HashMap<RunId, Checkpoint>>,
    pub saves: AtomicU64,
}

impl MemStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn get(&self, run: RunId) -> Option<Checkpoint> {
        self.runs.lock().unwrap().get(&run).cloned()
    }
}

#[async_trait]
impl CheckpointStore for MemStore {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
        Ok(self.runs.lock().unwrap().get(&run).cloned())
    }
    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
        let mut runs = self.runs.lock().unwrap();
        let actual = runs.get(&cp.run_id).map(|c| c.version);
        if actual != expected {
            return Err(StoreError::Conflict { expected, actual });
        }
        runs.insert(cp.run_id, cp.clone());
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
        let mut runs = self.runs.lock().unwrap();
        let before = runs.len();
        runs.retain(|_, c| !(c.status.is_terminal() && c.updated_at_ms < before_ms));
        Ok((before - runs.len()) as u64)
    }
    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let runs = self.runs.lock().unwrap();
        let mut out: Vec<RunSummary> = runs
            .values()
            .filter(|c| filter.agent.as_ref().is_none_or(|a| *a == c.agent.name))
            .filter(|c| filter.status.is_none_or(|s| s == c.status))
            .map(|c| RunSummary {
                run_id: c.run_id,
                agent: c.agent.name.clone(),
                status: c.status,
                version: c.version,
                updated_at_ms: c.updated_at_ms,
            })
            .collect();
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_at_ms));
        if let Some(l) = filter.limit {
            out.truncate(l as usize);
        }
        Ok(out)
    }
}

/// A settable wall clock.
#[derive(Default)]
pub struct FakeClock(pub AtomicU64);

impl FakeClock {
    pub fn at(ms: u64) -> Arc<Self> {
        Arc::new(FakeClock(AtomicU64::new(ms)))
    }
    pub fn advance(&self, ms: u64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}
