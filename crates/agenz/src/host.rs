//! Hosts: a callback table for Rust embedders, composition of several hosts, and the
//! built-in hooks (D-23).

use std::collections::HashMap;
use std::sync::Arc;

use agenz_model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, StatePatch, Value};
use agenz_ports::{Cx, Host, HumanReply, Registry, StateView, ToolSignature, async_trait};
use futures::future::BoxFuture;

/// Built-in hook names. A host may not register these (D-23).
pub const BUILTIN_HOOKS: &[&str] = &["cli", "mock", "defer", "webhook"];

pub type ToolFn = Arc<dyn Fn(Value, Cx) -> BoxFuture<'static, Result<Value, HostError>> + Send + Sync>;
pub type HandlerFn = Arc<dyn Fn(StateView, Cx) -> BoxFuture<'static, Result<StatePatch, HostError>> + Send + Sync>;
pub type HookFn = Arc<dyn Fn(AskRequest, Cx) -> BoxFuture<'static, Result<HumanReply, HostError>> + Send + Sync>;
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
    hooks: HashMap<String, HookFn>,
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

    pub fn hook<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(AskRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<HumanReply, HostError>> + Send + 'static,
    {
        self.hooks.insert(name.to_string(), Arc::new(move |r, cx| Box::pin(f(r, cx))));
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
        self.tools.is_empty() && self.handlers.is_empty() && self.hooks.is_empty() && self.llms.is_empty()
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
            hooks: sorted(self.hooks.keys().collect()),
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
    async fn ask_human(&self, hook: &str, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.hooks.get(hook) {
            Some(f) => f(request.clone(), cx.clone()).await,
            None => Err(HostError::NotRegistered { what: "hook".into(), name: hook.into() }),
        }
    }
    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.llms.get(handler) {
            Some(f) => f(request, cx.clone()).await,
            None => Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered"))),
        }
    }
}

/// Dispatches each callback to the first layer that registers the name, with the
/// built-in `defer` hook and an optional override for every hook.
#[derive(Clone, Default)]
pub struct CompositeHost {
    layers: Vec<Arc<dyn Host>>,
    registries: Vec<Registry>,
    /// When set, every hook resolves to this one (e.g. `mock` in tests, `defer` in the
    /// server).
    all_hooks: Option<Arc<dyn Host>>,
    hook_names: HashMap<String, Arc<dyn Host>>,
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

    /// Route every hook to `host`.
    pub fn all_hooks(mut self, host: Arc<dyn Host>) -> Self {
        self.all_hooks = Some(host);
        self
    }

    /// Route a built-in hook name (`cli`, `mock`, `webhook`) to `host`.
    pub fn builtin_hook(mut self, name: &str, host: Arc<dyn Host>) -> Self {
        self.hook_names.insert(name.to_string(), host);
        self
    }

    fn find(&self, pred: impl Fn(&Registry) -> bool) -> Option<&Arc<dyn Host>> {
        self.registries.iter().position(pred).map(|i| &self.layers[i])
    }
}

/// The built-in `defer` hook: always defers.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeferHook;

#[async_trait]
impl Host for DeferHook {
    fn registry(&self) -> Registry {
        Registry { hooks: vec!["defer".into()], ..Default::default() }
    }
    async fn call_tool(&self, name: &str, _: Value, _: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "tool".into(), name: name.into() })
    }
    async fn run_custom(&self, handler: &str, _: StateView, _: &Cx) -> Result<StatePatch, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() })
    }
    async fn ask_human(&self, _: &str, _: &AskRequest, _: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn custom_llm(&self, handler: &str, _: ChatRequest, _: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered")))
    }
}

#[async_trait]
impl Host for CompositeHost {
    fn registry(&self) -> Registry {
        let mut r = Registry::default();
        for x in &self.registries {
            r = r.merge(x.clone());
        }
        r.hooks.push("defer".into());
        r.hooks.extend(self.hook_names.keys().cloned());
        r.hooks.sort();
        r.hooks.dedup();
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
    async fn ask_human(&self, hook: &str, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        if let Some(h) = &self.all_hooks {
            return h.ask_human(hook, request, cx).await;
        }
        if let Some(h) = self.hook_names.get(hook) {
            return h.ask_human(hook, request, cx).await;
        }
        if hook == "defer" {
            return Ok(HumanReply::Defer);
        }
        match self.find(|r| r.has_hook(hook)) {
            Some(h) => h.ask_human(hook, request, cx).await,
            None => Err(HostError::NotRegistered { what: "hook".into(), name: hook.into() }),
        }
    }
    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        match self.find(|r| r.has_adapter(handler)) {
            Some(h) => h.custom_llm(handler, request, cx).await,
            None => Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered"))),
        }
    }
}
