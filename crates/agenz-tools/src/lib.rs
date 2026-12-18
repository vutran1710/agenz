//! Running what an agent reaches outside itself, without app code: tools from the agent
//! file, the server's `provide:` block, and the built-in channels to people.
//!
//! * [`FileTools`]: every tool the agent file says how to run, by `command` (a local
//!   program), `http` (an endpoint) or `mcp` (a tool on an MCP server, over HTTP or
//!   started locally over stdio). Built from a [`Program`](agenz_model::Program) and
//!   the agent's folder; applies each tool's `timeout` and `retries` ([`CallPolicy`]).
//! * [`ConfigHost`]: the [`Host`](agenz_ports::Host) of server mode, from the server
//!   config's `provide:` block ([`ProvideConfig`]): tools, `run:` handlers and people
//!   declared `{}`.
//! * [`HttpChannel`] and [`PauseChannel`]: the built-in `http` and `pause` channels to
//!   people ([`HumanChannel`](agenz_ports::HumanChannel)s). An `http` receiver answers
//!   in its response, or takes the question and answers later through `resume`.
//!
//! Configuration problems are [`ConfigErrors`], each at the place it is written
//! (`tools.<name>.<runner>`, `provide.<section>.<name>.<kind>`). A channel's `check`
//! message does not say where; the caller reports it at `ask.<name>.<kind>`.

mod command;
mod config;
mod error;
mod file;
mod host;
mod http;
mod human;
mod mcp;
mod mcp_stdio;
mod request;
mod retry;

pub use command::{ALWAYS_PASSED, EnvLookup, MAX_OUTPUT};
pub use config::{HandlerSource, PersonSource, ProvideConfig, ToolSource};
pub use error::{ConfigError, ConfigErrors};
pub use file::{FileTools, FileToolsOptions};
pub use host::ConfigHost;
pub use human::{HTTP_OPTIONS, HTTP_RETRY, HTTP_TIMEOUT, HttpChannel, IDEMPOTENCY_HEADER, PauseChannel};
pub use request::REQUEST_OPTIONS;
pub use retry::CallPolicy;

/// The MCP protocol revisions the MCP clients speak: the latest first, then the legacy
/// one they request in `initialize`.
pub const MCP_PROTOCOL_VERSIONS: [&str; 2] = [mcp::MODERN_VERSION, mcp::LEGACY_VERSION];
