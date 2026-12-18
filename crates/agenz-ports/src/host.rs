use agenz_model::{
    AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, Map, PersonDecl, RunId, SayRequest, Value,
};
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

/// The read-only view of a run that a `run:` handler receives beside its input.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct StateView {
    /// Set state fields (as the calling step sees them: a branch sees its own).
    pub state: Map<String, Value>,
    /// `$input`.
    pub input: String,
    /// `$context`.
    pub context: Map<String, Value>,
    pub run_id: Option<RunId>,
}

impl StateView {
    /// Look up a state field.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.state.get(name)
    }
}

/// A registered tool, with what the app said about it. The agent file's own
/// `description` and `input` come first; these fill in what the file leaves out.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolSignature {
    pub name: String,
    /// Parameter names, when known (Python `inspect.signature`).
    #[serde(default)]
    pub params: Option<Vec<String>>,
    /// From the docstring or the registration call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the arguments, from type hints or the registration call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
}

/// What a host provides, for the registration check.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Registry {
    pub tools: Vec<ToolSignature>,
    pub handlers: Vec<String>,
    /// People the host answers for (names from `ask:`, or `user`).
    pub people: Vec<String>,
    pub adapters: Vec<String>,
}

impl Registry {
    pub fn has_tool(&self, n: &str) -> bool {
        self.tools.iter().any(|t| t.name == n)
    }
    pub fn has_handler(&self, n: &str) -> bool {
        self.handlers.iter().any(|t| t == n)
    }
    pub fn has_person(&self, n: &str) -> bool {
        self.people.iter().any(|t| t == n)
    }
    pub fn tool(&self, n: &str) -> Option<&ToolSignature> {
        self.tools.iter().find(|t| t.name == n)
    }
    pub fn has_adapter(&self, n: &str) -> bool {
        self.adapters.iter().any(|t| t == n)
    }
    /// Union of two registries.
    pub fn merge(mut self, other: Registry) -> Registry {
        self.tools.extend(other.tools);
        self.handlers.extend(other.handlers);
        self.people.extend(other.people);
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

    /// `tool` steps and tool calls a model makes. `input` has been checked against the
    /// tool's `input:` shape, when it has one.
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError>;

    /// `run:` steps: the handler gets the step's `with:` value and a view of the run,
    /// and returns the step's result.
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError>;

    /// Put a question to `person` (a name in the agent's `ask:` block, or `user`): answer
    /// now, or defer (pause until the answer comes through `resume`).
    async fn ask_person(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;

    /// Tell `person` what a `say:` step says, on their channel. Nothing comes back; an
    /// error fails the step. By default nothing is delivered beyond the run's `said`
    /// event.
    async fn tell_person(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        let _ = (person, request, cx);
        Ok(())
    }

    /// `type: custom` gateways.
    async fn custom_llm(&self, gateway: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError>;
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
    async fn run_handler(&self, name: &str, _input: Value, _state: StateView, _cx: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: name.into() })
    }
    /// Nobody answers here: every ask pauses the run.
    async fn ask_person(&self, _person: &PersonDecl, _request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn custom_llm(&self, gateway: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom gateway `{gateway}` is not registered")))
    }
}
