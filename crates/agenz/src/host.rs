//! Hosts: a callback table for Rust embedders, and the composition of several hosts
//! that decides who answers each ask.

use std::collections::HashMap;
use std::sync::Arc;

use agenz_model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, HumanDecl, StatePatch, Value};
use agenz_ports::{Cx, Host, HumanChannel, HumanReply, Registry, StateView, ToolSignature, async_trait};
use futures::future::BoxFuture;
use indexmap::IndexMap;

pub type ToolFn = Arc<dyn Fn(Value, Cx) -> BoxFuture<'static, Result<Value, HostError>> + Send + Sync>;
pub type HandlerFn = Arc<dyn Fn(StateView, Cx) -> BoxFuture<'static, Result<StatePatch, HostError>> + Send + Sync>;
pub type AskFn = Arc<dyn Fn(AskRequest, Cx) -> BoxFuture<'static, Result<HumanReply, HostError>> + Send + Sync>;
pub type LlmFn = Arc<dyn Fn(ChatRequest, Cx) -> BoxFuture<'static, Result<ChatResponse, GatewayError>> + Send + Sync>;

/// A [`Host`] made of registered closures.
///
/// ```no_run
/// # use agenz::host::FnHost;
/// let host = FnHost::new()
///     .tool("lookup_invoice", |input, _cx| async move { Ok(serde_json::json!({"amount": 40, "status": "paid"})) });
/// ```
#[derive(Clone, Default)]
pub struct FnHost {
    tools: HashMap<String, ToolFn>,
    handlers: HashMap<String, HandlerFn>,
    humans: HashMap<String, AskFn>,
    llms: HashMap<String, LlmFn>,
}

impl FnHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tool<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, HostError>> + Send + 'static,
    {
        self.tools.insert(name.to_string(), Arc::new(move |v, cx| Box::pin(f(v, cx))));
        self
    }

    pub fn handler<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(StateView, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<StatePatch, HostError>> + Send + 'static,
    {
        self.handlers.insert(name.to_string(), Arc::new(move |v, cx| Box::pin(f(v, cx))));
        self
    }

    /// Answer `ask:<name>(...)`: `name` is a person declared under `humans:`, or
    /// `caller` for a plain `ask(...)`. Return an answer, or [`HumanReply::Defer`] to
    /// pause the run.
    pub fn ask<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(AskRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<HumanReply, HostError>> + Send + 'static,
    {
        self.humans.insert(name.to_string(), Arc::new(move |r, cx| Box::pin(f(r, cx))));
        self
    }

    pub fn llm<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(ChatRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ChatResponse, GatewayError>> + Send + 'static,
    {
        self.llms.insert(name.to_string(), Arc::new(move |r, cx| Box::pin(f(r, cx))));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.handlers.is_empty() && self.humans.is_empty() && self.llms.is_empty()
    }
}

#[async_trait]
impl Host for FnHost {
    fn registry(&self) -> Registry {
        let mut tools: Vec<ToolSignature> =
            self.tools.keys().map(|n| ToolSignature { name: n.clone(), params: None }).collect();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let sorted = |m: Vec<&String>| {
            let mut v: Vec<String> = m.into_iter().cloned().collect();
            v.sort();
            v
        };
        Registry {
            tools,
            handlers: sorted(self.handlers.keys().collect()),
            humans: sorted(self.humans.keys().collect()),
            adapters: sorted(self.llms.keys().collect()),
        }
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        match self.tools.get(name) {
            Some(f) => f(input, cx.clone()).await,
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }
    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError> {
        match self.handlers.get(handler) {
            Some(f) => f(view, cx.clone()).await,
            None => Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() }),
        }
    }
    async fn ask_human(&self, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.humans.get(&request.to) {
            Some(f) => f(request.clone(), cx.clone()).await,
            None => Ok(HumanReply::Defer),
        }
    }
    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.llms.get(handler) {
            Some(f) => f(request, cx.clone()).await,
            None => Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered"))),
        }
    }
}

/// Asks to people with a channel, each put through the [`HumanChannel`] for its kind.
#[derive(Clone, Default)]
pub struct ChannelHost {
    people: IndexMap<String, (HumanDecl, Arc<dyn HumanChannel>)>,
}

impl ChannelHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reach `person` through `channel`.
    pub fn person(mut self, person: HumanDecl, channel: Arc<dyn HumanChannel>) -> Self {
        self.people.insert(person.name.clone(), (person, channel));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.people.is_empty()
    }
}

#[async_trait]
impl Host for ChannelHost {
    fn registry(&self) -> Registry {
        Registry { humans: self.people.keys().cloned().collect(), ..Default::default() }
    }
    async fn call_tool(&self, name: &str, _input: Value, _cx: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "tool".into(), name: name.into() })
    }
    async fn run_custom(&self, handler: &str, _view: StateView, _cx: &Cx) -> Result<StatePatch, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() })
    }
    async fn ask_human(&self, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.people.get(&request.to) {
            Some((person, channel)) => channel.ask(person, request, cx).await,
            None => Ok(HumanReply::Defer),
        }
    }
    async fn custom_llm(&self, handler: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered")))
    }
}

/// Dispatches each callback to the first layer that registers the name.
///
/// An ask goes, in order, to: the `answer_all` host if one is set (it alone answers);
/// the `answer_first` host, whose answers win (when it defers, the ask goes on); the
/// first layer that answers for the person asked; the `fallback` host; and otherwise
/// the run pauses.
#[derive(Clone, Default)]
pub struct CompositeHost {
    layers: Vec<Arc<dyn Host>>,
    registries: Vec<Registry>,
    answer_all: Option<Arc<dyn Host>>,
    answer_first: Option<Arc<dyn Host>>,
    fallback: Option<Arc<dyn Host>>,
}

impl CompositeHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a layer. Earlier layers win.
    pub fn layer(mut self, host: Arc<dyn Host>) -> Self {
        self.registries.push(host.registry());
        self.layers.push(host);
        self
    }

    /// Every ask goes to `host`, and nowhere else (the test runner's mocked answers).
    pub fn answer_all(mut self, host: Arc<dyn Host>) -> Self {
        self.answer_all = Some(host);
        self
    }

    /// Every ask goes to `host` first; when it defers, the ask goes on as usual.
    pub fn answer_first(mut self, host: Arc<dyn Host>) -> Self {
        self.answer_first = Some(host);
        self
    }

    /// Asks no layer answers go to `host` instead of pausing the run (the CLI's
    /// terminal prompt).
    pub fn fallback(mut self, host: Arc<dyn Host>) -> Self {
        self.fallback = Some(host);
        self
    }

    fn find(&self, pred: impl Fn(&Registry) -> bool) -> Option<&Arc<dyn Host>> {
        self.registries.iter().position(pred).map(|i| &self.layers[i])
    }
}

#[async_trait]
impl Host for CompositeHost {
    fn registry(&self) -> Registry {
        let mut r = Registry::default();
        for x in &self.registries {
            r = r.merge(x.clone());
        }
        r.humans.sort();
        r.humans.dedup();
        r
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        match self.find(|r| r.has_tool(name)) {
            Some(h) => h.call_tool(name, input, cx).await,
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }
    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError> {
        match self.find(|r| r.has_handler(handler)) {
            Some(h) => h.run_custom(handler, view, cx).await,
            None => Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() }),
        }
    }
    async fn ask_human(&self, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        if let Some(h) = &self.answer_all {
            return h.ask_human(request, cx).await;
        }
        if let Some(h) = &self.answer_first
            && let HumanReply::Answer(v) = h.ask_human(request, cx).await?
        {
            return Ok(HumanReply::Answer(v));
        }
        if let Some(h) = self.find(|r| r.has_human(&request.to)) {
            return h.ask_human(request, cx).await;
        }
        match &self.fallback {
            Some(h) => h.ask_human(request, cx).await,
            None => Ok(HumanReply::Defer),
        }
    }
    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.find(|r| r.has_adapter(handler)) {
            Some(h) => h.custom_llm(handler, request, cx).await,
            None => Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered"))),
        }
    }
}
