//! Agenz: an in-process runtime for agents written as YAML.
//!
//! ```no_run
//! # async fn demo() -> Result<(), agenz::AgentError> {
//! use agenz::Agent;
//! let support = Agent::from_file("support.agenz.yaml")
//!     .tool("lookup_invoice", |input, _cx| async move { Ok(serde_json::json!({"amount": 40, "status": "paid"})) })
//!     .build()?;
//! let result = support.run(serde_json::json!({"message": "refund order 123", "customer_id": "c1"})).await?;
//! println!("{:?} {:?}", result.status, result.output);
//! # Ok(()) }
//! ```

mod agent;
pub mod host;
pub mod testing;

pub use agent::{Agent, AgentBuilder, AgentError, Checkpoints, RegistrationError, RunStream};
pub use agenz_engine::{
    Engine, EngineError, EngineOptions, EnvFn, EventSink, MockReply, RunOptions, StepMocks, ask_key, result_of,
};
pub use agenz_gateways as gateways;
pub use agenz_loader::{LoadOptions, Loaded, load, mermaid, validate};
pub use agenz_model as model;
pub use agenz_model::{
    AskRequest, Diagnostic, Event, EventEnvelope, LoadErrors, Program, RunError, RunId, RunResult, RunStatus,
    StatePatch, Write,
};
pub use agenz_ports as ports;
pub use agenz_ports::{CancellationToken, CheckpointStore, Cx, Host, HumanReply, StateView};
pub use agenz_stores as stores;
pub use agenz_tools as tools;
pub use host::{CompositeHost, DeferHook, FnHost};

/// JSON Schema of the agent file format (`agenz schema`).
pub const FILE_SCHEMA: &str = include_str!("../../../schema/agenz-v1.schema.json");

/// `agent_swarm` is reserved for v2.
pub fn agent_swarm() -> Result<(), &'static str> {
    Err("agent_swarm is not implemented in v1")
}
