//! Agenz is a **declarative runtime for customer-facing agents**, used as a library inside
//! your Rust app.
//!
//! An agent your customers talk to (a support chat, a refund desk, a booking assistant)
//! has to be predictable. In Agenz each one is a YAML file with typed data, every step and
//! every hand-off to a person, and it runs exactly as written: the model fills in only what
//! a step asks of it, and every answer is checked against the types the file declares.
//!
//! ![A refund-desk run: the conversation, the agent file's steps and its graph, with the
//! current step highlighted](https://vutran1710.github.io/agenz/assets/demo.gif)
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! agenz = "0.6"
//! serde_json = "1"
//! tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
//! ```
//!
//! `refund-desk.agent.yaml` sorts the customer's message, asks a colleague, and tells the
//! customer what happened:
//!
//! ```yaml
//! name: refund-desk
//! model: anthropic/claude-haiku-5-5       # through OpenRouter: set OPENROUTER_API_KEY
//! types:
//!   Decision: one of [approve, reject]
//! ask:
//!   customer: pause
//!   bill_leader: {}                       # the app answers for the bill leader
//! steps:
//!   topic:
//!     type: classify
//!     next:
//!       refund: approval
//!       off_topic: { to: end, say: { customer: "I can only help with refunds." } }
//!   approval:
//!     ask: { bill_leader: "Refund it? They wrote: {{ $run.input }}" }
//!     choices: Decision
//!     next:
//!       approve: { to: end, say: { customer: "Your refund is on its way." } }
//!       reject: { to: end, say: { customer: "We can't refund this order." } }
//! ```
//!
//! ```no_run
//! use agenz::{Agent, HumanReply};
//! use serde_json::json;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let desk = Agent::from_file("refund-desk.agent.yaml")
//!         // Answer for the bill leader in code; return HumanReply::Defer to pause instead.
//!         .person("bill_leader", |_question, _cx| async { Ok(HumanReply::Answer(json!("approve"))) })
//!         .build()?;
//!     let result = desk.run("I was charged twice for order 1042").await?;
//!     println!("{:?} {:?}", result.status, result.output);
//!     Ok(())
//! }
//! ```
//!
//! # How it fits together
//!
//! - [`Agent::from_file`] loads and checks the file, and returns an [`AgentBuilder`] on which
//!   the app registers what the file leaves to it: [tools](AgentBuilder::tool),
//!   [`run:` handlers](AgentBuilder::handler), [people](AgentBuilder::person),
//!   [channels](AgentBuilder::channel) and [custom models](AgentBuilder::llm).
//!   [`build`](AgentBuilder::build) fails with [`RegistrationError`] when something is
//!   missing.
//! - [`Agent::run`] returns a [`RunResult`]. A run that waits for a person ends `paused`,
//!   with the questions in [`RunResult::pending`]; [`Agent::resume`] continues it with the
//!   answers, from this process or any other that shares the [checkpoint
//!   store](Checkpoints).
//! - [`Agent::stream`] yields the run's [`Event`]s as they happen.
//! - [`testing`] runs `*.test.yaml` files: mocked runs that need no model.
//!
//! # More
//!
//! - [The Rust guide](https://vutran1710.github.io/agenz/docs/rust.html): tools, handlers,
//!   pausing and resuming, streaming and tests, step by step
//! - [The agent file reference](https://vutran1710.github.io/agenz/docs/agent-file.html):
//!   every field and rule
//! - [Docs and a live demo](https://vutran1710.github.io/agenz/)
//! - [`agenz-cli`](https://crates.io/crates/agenz-cli): `agenz validate`, `graph`, `run`,
//!   `test` and `serve`
//! - [Python](https://pypi.org/project/agenz/) and [Node.js](https://www.npmjs.com/package/agenz)
//!   packages with the same API
#![doc(
    html_logo_url = "https://vutran1710.github.io/agenz/assets/logo/agenz-icon.png",
    html_favicon_url = "https://vutran1710.github.io/agenz/assets/favicon.svg"
)]

mod agent;
pub mod files;
pub mod host;
pub mod testing;

pub use agent::{Agent, AgentBuilder, AgentError, Checkpoints, RegistrationError, RunStream};
pub use agenz_engine::{
    Engine, EngineError, EngineOptions, EnvFn, EventSink, MockReply, RunOptions, StepMocks, result_of, validate_answer,
};
pub use agenz_gateways as gateways;
pub use agenz_loader as loader;
pub use agenz_loader::{LoadOptions, Loaded, PromptsFn, load, mermaid};
pub use agenz_model as model;
pub use agenz_model::{
    AskRequest, Diagnostic, Event, EventEnvelope, LoadErrors, Program, RunError, RunId, RunInput, RunResult, RunStatus,
};
pub use agenz_ports as ports;
pub use agenz_ports::{
    CancellationToken, CheckpointStore, Cx, Host, HumanChannel, HumanReply, StateView, ToolSignature,
};
pub use agenz_stores as stores;
pub use agenz_tools as tools;
pub use host::{CompositeHost, FnHost};

/// JSON Schema of the agent file format (`agenz schema`).
pub const FILE_SCHEMA: &str = include_str!("../schema/agenz-v1.schema.json");

/// Every diagnostic for an agent file: the loader's, then, when it loads, the config of
/// every person on the built-in `http` channel, checked the way creating the agent
/// would. Plugin kinds are checked by their plugins when the agent is created.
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
/// built, as diagnostics at `ask.<name>.http`.
pub fn check_builtin_channels(program: &Program) -> Vec<Diagnostic> {
    let Ok(http) = tools::HttpChannel::new() else { return vec![] };
    program
        .people
        .values()
        .filter(|p| p.channel.kind == model::channel_kind::HTTP)
        .filter_map(|p| {
            let e = http.check(p).err()?;
            let path = format!("ask.{}.http", p.name);
            let message = e.strip_prefix(&format!("{path}: ")).unwrap_or(&e).to_string();
            Some(Diagnostic::new(model::DiagCode::Parse, path, message))
        })
        .collect()
}

/// `agent_swarm` is reserved for v2.
pub fn agent_swarm() -> Result<(), &'static str> {
    Err("agent_swarm is not implemented in v1")
}
