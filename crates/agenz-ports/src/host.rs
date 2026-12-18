use agenz_model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, Map, RunId, StatePatch, Value};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::Cx;

/// The reply to an `ask`.
#[derive(Clone, Debug, PartialEq)]
pub enum HumanReply {
    /// An answer; validated and used immediately.
    Answer(Value),
    /// Checkpoint the run and pause; the answer arrives through `resume`.
    Defer,
}

/// The read-only view a `custom` handler receives.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct StateView {
    /// Set state fields.
    pub state: Map<String, Value>,
    /// Run inputs.
    pub input: Map<String, Value>,
    pub run_id: Option<RunId>,
}

impl StateView {
    /// Look up a state field, then an input of the same name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.state.get(name).or_else(|| self.input.get(name))
    }

    /// State and inputs merged into one object (state wins).
    pub fn merged(&self) -> Map<String, Value> {
        let mut m = self.input.clone();
        for (k, v) in &self.state {
            m.insert(k.clone(), v.clone());
        }
        m
    }
}

/// A registered tool, with its introspected signature when the binding can provide it.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolSignature {
    pub name: String,
    /// Parameter names, when known (Python `inspect.signature`).
    #[serde(default)]
    pub params: Option<Vec<String>>,
}

/// What a host provides, for the registration check.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Registry {
    pub tools: Vec<ToolSignature>,
    pub handlers: Vec<String>,
    /// Humans the host answers for (names from `humans:`, or `caller`).
    pub humans: Vec<String>,
    pub adapters: Vec<String>,
}

impl Registry {
    pub fn has_tool(&self, n: &str) -> bool {
        self.tools.iter().any(|t| t.name == n)
    }
    pub fn has_handler(&self, n: &str) -> bool {
        self.handlers.iter().any(|t| t == n)
    }
    pub fn has_human(&self, n: &str) -> bool {
        self.humans.iter().any(|t| t == n)
    }
    pub fn has_adapter(&self, n: &str) -> bool {
        self.adapters.iter().any(|t| t == n)
    }
    /// Union of two registries.
    pub fn merge(mut self, other: Registry) -> Registry {
        self.tools.extend(other.tools);
        self.handlers.extend(other.handlers);
        self.humans.extend(other.humans);
        self.adapters.extend(other.adapters);
        self
    }
}

/// All side-effecting code the host supplies. Each language binding implements this
/// once as a callback table.
#[async_trait]
pub trait Host: Send + Sync {
    /// The names this host provides.
    fn registry(&self) -> Registry;

    /// `tool` steps and tool calls inside `llm` steps. Must return JSON matching the
    /// tool's output contract (checked by the engine).
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError>;

    /// `custom` steps: return field writes.
    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError>;

    /// `ask(...)` and `ask:<name>(...)`: answer now, or defer (pause the run until the
    /// answer comes through `resume`). `request.to` says who is asked.
    async fn ask_human(&self, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;

    /// `adapter: custom` gateways.
    async fn custom_llm(&self, handler: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError>;
}

/// A host that provides nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHost;

#[async_trait]
impl Host for NoHost {
    fn registry(&self) -> Registry {
        Registry::default()
    }
    async fn call_tool(&self, name: &str, _input: Value, _cx: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "tool".into(), name: name.into() })
    }
    async fn run_custom(&self, handler: &str, _view: StateView, _cx: &Cx) -> Result<StatePatch, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() })
    }
    /// Nobody answers here: every ask pauses the run.
    async fn ask_human(&self, _request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn custom_llm(&self, handler: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom adapter `{handler}` is not registered")))
    }
}
