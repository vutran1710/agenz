//! Hosts: a callback table for Rust embedders, and the composition that decides who
//! runs each tool and who answers each ask.

use std::collections::HashMap;
use std::sync::Arc;

use agenz_model::{
    AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, PersonDecl, Program, SayRequest, ToolRunner, Value,
    channel_kind,
};
use agenz_ports::{Cx, Host, HumanChannel, HumanReply, Registry, StateView, ToolSignature, async_trait};
use agenz_tools::FileTools;
use futures::future::BoxFuture;

pub type ToolFn = Arc<dyn Fn(Value, Cx) -> BoxFuture<'static, Result<Value, HostError>> + Send + Sync>;
pub type HandlerFn = Arc<dyn Fn(Value, StateView, Cx) -> BoxFuture<'static, Result<Value, HostError>> + Send + Sync>;
pub type PersonFn = Arc<dyn Fn(AskRequest, Cx) -> BoxFuture<'static, Result<HumanReply, HostError>> + Send + Sync>;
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
    tools: HashMap<String, (ToolSignature, ToolFn)>,
    handlers: HashMap<String, HandlerFn>,
    people: HashMap<String, PersonFn>,
    llms: HashMap<String, LlmFn>,
}

impl FnHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// A tool the agent file declares `{}`. It gets the call's input (checked against
    /// the tool's `input:` type, when it has one) and returns the tool's result.
    pub fn tool<F, Fut>(self, name: &str, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, HostError>> + Send + 'static,
    {
        self.tool_with(ToolSignature { name: name.to_string(), ..Default::default() }, f)
    }

    /// [`tool`](Self::tool) with what the app says about it: a description and an input
    /// schema shown to the model when the agent file gives none.
    pub fn tool_with<F, Fut>(mut self, signature: ToolSignature, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, HostError>> + Send + 'static,
    {
        let f: ToolFn = Arc::new(move |v, cx| Box::pin(f(v, cx)));
        self.tools.insert(signature.name.clone(), (signature, f));
        self
    }

    /// A `run:` handler: it gets the step's `with:` value and a read-only view of the
    /// run, and returns the step's result.
    pub fn handler<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Value, StateView, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, HostError>> + Send + 'static,
    {
        self.handlers.insert(name.to_string(), Arc::new(move |v, s, cx| Box::pin(f(v, s, cx))));
        self
    }

    /// Answer the questions put to `name`, a person in the agent's `ask:` block (or
    /// `user` when it has none). Return an answer, or [`HumanReply::Defer`] to pause
    /// the run until `resume` brings the answer. A handler wins over the person's
    /// channel.
    pub fn person<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(AskRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<HumanReply, HostError>> + Send + 'static,
    {
        self.people.insert(name.to_string(), Arc::new(move |r, cx| Box::pin(f(r, cx))));
        self
    }

    /// The model behind a `type: custom` gateway.
    pub fn llm<F, Fut>(mut self, gateway: &str, f: F) -> Self
    where
        F: Fn(ChatRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ChatResponse, GatewayError>> + Send + 'static,
    {
        self.llms.insert(gateway.to_string(), Arc::new(move |r, cx| Box::pin(f(r, cx))));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.handlers.is_empty() && self.people.is_empty() && self.llms.is_empty()
    }
}

fn sorted<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut v: Vec<String> = names.cloned().collect();
    v.sort();
    v
}

#[async_trait]
impl Host for FnHost {
    fn registry(&self) -> Registry {
        let mut tools: Vec<ToolSignature> = self.tools.values().map(|(s, _)| s.clone()).collect();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Registry {
            tools,
            handlers: sorted(self.handlers.keys()),
            people: sorted(self.people.keys()),
            adapters: sorted(self.llms.keys()),
        }
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        match self.tools.get(name) {
            Some((_, f)) => f(input, cx.clone()).await,
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError> {
        match self.handlers.get(name) {
            Some(f) => f(input, state, cx.clone()).await,
            None => Err(HostError::NotRegistered { what: "handler".into(), name: name.into() }),
        }
    }
    async fn ask_person(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.people.get(&person.name) {
            Some(f) => f(request.clone(), cx.clone()).await,
            None => Ok(HumanReply::Defer),
        }
    }
    async fn custom_llm(&self, gateway: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.llms.get(gateway) {
            Some(f) => f(request, cx.clone()).await,
            None => Err(GatewayError::Config(format!("custom gateway `{gateway}` is not registered"))),
        }
    }
}

/// Everything one agent reaches outside itself, put together.
///
/// * Tools declared `{}` go to the first layer that registers them; tools declared with
///   `command`, `http` or `mcp` run from the agent file ([`FileTools`]).
/// * `run:` handlers and custom gateways go to the first layer that registers them.
/// * An ask goes, in order, to: the `answer_all` host if one is set (it alone
///   answers); the `answer_first` host, whose answers win (when it defers, the ask goes
///   on); the first layer that answers for the person; the person's channel (`http` or
///   a plugin); the `fallback` host (the CLI's terminal), for people with no channel
///   that answers (`pause`, `cli`, the implicit `user`); and otherwise the run pauses.
/// * A `say:` goes to the `answer_all` host alone when one is set (mocked runs reach no
///   channel); otherwise to the person's channel (`http` or a plugin), else the
///   `fallback` host. People declared `{}`, `pause` and the implicit `user` get only the
///   run's `said` event.
#[derive(Clone, Default)]
pub struct CompositeHost {
    layers: Vec<Arc<dyn Host>>,
    registries: Vec<Registry>,
    /// The declared runner of every tool in the agent file.
    runners: HashMap<String, ToolRunner>,
    file_tools: Option<Arc<FileTools>>,
    /// Channels by kind.
    channels: HashMap<String, Arc<dyn HumanChannel>>,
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

    /// Run the agent file's own tools (those declared with a runner) with `tools`.
    pub fn file_tools(mut self, program: &Program, tools: Arc<FileTools>) -> Self {
        self.runners = program.tools.iter().map(|(n, t)| (n.clone(), t.runner)).collect();
        self.file_tools = Some(tools);
        self
    }

    /// Reach the people declared with `kind` through `channel`.
    pub fn channel(mut self, channel: Arc<dyn HumanChannel>) -> Self {
        self.channels.insert(channel.kind().to_string(), channel);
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

    /// Asks no layer or channel answers go to `host` instead of pausing the run (the
    /// CLI's terminal prompt).
    pub fn fallback(mut self, host: Arc<dyn Host>) -> Self {
        self.fallback = Some(host);
        self
    }

    fn find(&self, pred: impl Fn(&Registry) -> bool) -> Option<&Arc<dyn Host>> {
        self.registries.iter().position(pred).map(|i| &self.layers[i])
    }

    /// Whether the tool runs from the agent file rather than the app.
    fn runs_from_file(&self, name: &str) -> bool {
        matches!(self.runners.get(name), Some(r) if *r != ToolRunner::App)
    }
}

#[async_trait]
impl Host for CompositeHost {
    fn registry(&self) -> Registry {
        let mut r = Registry::default();
        for x in &self.registries {
            r = r.merge(x.clone());
        }
        if let Some(ft) = &self.file_tools {
            r.tools.extend(ft.names().map(|n| ToolSignature { name: n.to_string(), ..Default::default() }));
        }
        r.people.sort();
        r.people.dedup();
        r
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        if self.runs_from_file(name)
            && let Some(ft) = &self.file_tools
        {
            return ft.call(name, input, cx).await;
        }
        match self.find(|r| r.has_tool(name)) {
            Some(h) => h.call_tool(name, input, cx).await,
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError> {
        match self.find(|r| r.has_handler(name)) {
            Some(h) => h.run_handler(name, input, state, cx).await,
            None => Err(HostError::NotRegistered { what: "handler".into(), name: name.into() }),
        }
    }
    async fn ask_person(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        if let Some(h) = &self.answer_all {
            return h.ask_person(person, request, cx).await;
        }
        if let Some(h) = &self.answer_first
            && let HumanReply::Answer(v) = h.ask_person(person, request, cx).await?
        {
            return Ok(HumanReply::Answer(v));
        }
        if let Some(h) = self.find(|r| r.has_person(&person.name)) {
            return h.ask_person(person, request, cx).await;
        }
        let kind = person.channel.kind.as_str();
        let built_in = [channel_kind::APP, channel_kind::PAUSE, channel_kind::CLI].contains(&kind);
        if !built_in && let Some(c) = self.channels.get(kind) {
            return c.ask(person, request, cx).await;
        }
        match &self.fallback {
            Some(h) => h.ask_person(person, request, cx).await,
            None => Ok(HumanReply::Defer),
        }
    }
    async fn tell_person(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        if let Some(h) = &self.answer_all {
            return h.tell_person(person, request, cx).await;
        }
        let kind = person.channel.kind.as_str();
        let built_in = [channel_kind::APP, channel_kind::PAUSE, channel_kind::CLI].contains(&kind);
        if !built_in && let Some(c) = self.channels.get(kind) {
            return c.say(person, request, cx).await;
        }
        match &self.fallback {
            Some(h) => h.tell_person(person, request, cx).await,
            None => Ok(()),
        }
    }
    async fn custom_llm(&self, gateway: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.find(|r| r.has_adapter(gateway)) {
            Some(h) => h.custom_llm(gateway, request, cx).await,
            None => Err(GatewayError::Config(format!("custom gateway `{gateway}` is not registered"))),
        }
    }
}
