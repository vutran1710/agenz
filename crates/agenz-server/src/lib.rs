//! `agenz serve`: Agenz agents as a standalone HTTP server.
//!
//! The same engine runs underneath as when embedded; the server adds three protocol
//! surfaces over one run supervisor:
//!
//! * a native REST API with SSE (`/v1/...`): start, get, long-poll, stream with
//!   `Last-Event-ID` replay, resume and cancel runs; health, readiness, Prometheus
//!   metrics and an OpenAPI 3.1 document;
//! * AG-UI 1.0 over SSE (`POST /agui/{agent}`), for chat and app frontends;
//! * A2A v1.0 (JSON-RPC, `POST /a2a/{agent}`, Agent Card at
//!   `/a2a/{agent}/.well-known/agent-card.json`), for other agents.
//!
//! A run takes text in (`$input`) and the caller's facts (`$context`, from the request
//! and, with `context_from_token`, from the caller's JWT) and gives the last step's
//! result out. Tools, `run:` handlers and people an agent declares `{}` come from the
//! config's `provide:` block; an agent that needs something the server cannot supply
//! refuses to start.
//!
//! Every route except `/healthz` and `/readyz` requires an API key or a JWT. Each run
//! invocation is one Tokio task admitted through a server-wide and a per-agent
//! semaphore with a bounded queue (`429` with `Retry-After` when full).
//!
//! ```no_run
//! # async fn demo() -> Result<(), agenz_server::ServerError> {
//! let config = agenz_server::ServerConfig::from_file(std::path::Path::new("server.agenz.yaml"))?;
//! let server = agenz_server::build(config).await?;
//! server.serve(agenz_server::shutdown_signal()).await
//! # }
//! ```
//!
//! Module layering: `routes` (HTTP) → `protocols` (`rest`, `agui`, `a2a`: pure wire
//! mappings) → the `agenz` facade; plus `config`, `registry` (served agents), `runs`
//! (supervisor, admission, event buffers), `auth` and `metrics`.

mod auth;
pub mod config;
mod error;
mod metrics;
mod protocols;
mod registry;
mod routes;
mod runs;
mod server;

pub use config::{
    ApiKey, ApiKeys, AuthConfig, CheckpointsConfig, EventsConfig, JwtConfig, LimitsConfig, OneOrMany, ProtocolsConfig,
    ServerConfig, StoreKind,
};
pub use error::{AgentProblem, ServerError};
pub use server::{Server, build, run_from_config_file, shutdown_signal};

/// The AG-UI protocol version served at `/agui/{agent}`.
pub const AGUI_PROTOCOL_VERSION: &str = protocols::agui::PROTOCOL_VERSION;
/// The A2A protocol version served at `/a2a/{agent}`.
pub const A2A_PROTOCOL_VERSION: &str = protocols::a2a::PROTOCOL_VERSION;
/// The A2A specification release the mapping follows.
pub const A2A_SPEC_RELEASE: &str = protocols::a2a::SPEC_RELEASE;
