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
pub mod files;
pub mod host;
pub mod testing;

pub use agent::{Agent, AgentBuilder, AgentError, Checkpoints, RegistrationError, RunStream};
pub use agenz_engine::{
    Engine, EngineError, EngineOptions, EnvFn, EventSink, MockReply, RunOptions, StepMocks, ask_key, result_of,
};
pub use agenz_gateways as gateways;
pub use agenz_loader::{LoadOptions, Loaded, PromptsFn, load, mermaid};
pub use agenz_model as model;
pub use agenz_model::{
    AskRequest, Diagnostic, Event, EventEnvelope, LoadErrors, Program, RunError, RunId, RunResult, RunStatus,
    StatePatch, Write,
};
pub use agenz_ports as ports;
pub use agenz_ports::{CancellationToken, CheckpointStore, Cx, Host, HumanChannel, HumanReply, StateView};
pub use agenz_stores as stores;
pub use agenz_tools as tools;
pub use host::{ChannelHost, CompositeHost, FnHost};

/// JSON Schema of the agent file format (`agenz schema`).
pub const FILE_SCHEMA: &str = include_str!("../schema/agenz-v1.schema.json");

/// Every diagnostic for an agent file: the loader's, then, when it loads, the config of
/// every person on a built-in channel (`http`) checked the way creating the agent would.
/// Plugin kinds are checked by their plugins when the agent is created.
pub fn validate(src: &str, opts: &LoadOptions) -> Vec<Diagnostic> {
    match load(src, opts) {
        Ok(l) => {
            let mut d = check_builtin_channels(&l.program);
            d.extend(l.warnings);
            d
        }
        Err(e) => e.diagnostics,
    }
}

/// The `http` config of every person on that channel, checked as when the agent is
/// built, as diagnostics at `humans.<name>.http`.
pub fn check_builtin_channels(program: &Program) -> Vec<Diagnostic> {
    let Ok(http) = tools::HttpHumans::new() else { return vec![] };
    program
        .humans
        .values()
        .filter(|p| p.channel_kind() == Some("http"))
        .filter_map(|p| {
            use agenz_ports::HumanChannel;
            let e = http.check(p).err()?;
            let path = format!("humans.{}.http", p.name);
            let message = e.strip_prefix(&format!("{path}: ")).unwrap_or(&e).to_string();
            Some(Diagnostic::new(model::DiagCode::Parse, path, message))
        })
        .collect()
}

/// `agent_swarm` is reserved for v2.
pub fn agent_swarm() -> Result<(), &'static str> {
    Err("agent_swarm is not implemented in v1")
}
