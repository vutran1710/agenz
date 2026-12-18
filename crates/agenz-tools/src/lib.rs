//! Hosts that reach the outside over HTTP: [`ConfigHost`], the `Host` of server mode,
//! built from configuration, and [`HttpHumans`], which asks the people an agent declares
//! with an `http` channel.
//!
//! `agenz serve` has no host code, so tools and `custom` step handlers are declared in
//! the server config and served by [`ConfigHost`]:
//!
//! * `tools.<name>.http`: an HTTP endpoint taking the tool input as JSON.
//! * `tools.<name>.mcp`: a tool on a remote MCP server (Streamable HTTP, both the
//!   2026-07-28 and the 2025-xx protocol eras).
//! * `handlers.<name>.http`: an HTTP endpoint taking `{ state, input, run_id }` and
//!   returning a state patch.

mod config;
mod host;
mod http;
mod human;
mod mcp;

pub use config::{HandlerSource, HttpTarget, McpTarget, ToolSource, ToolsConfig};
pub use host::ConfigHost;
pub use human::{HTTP_OPTIONS, HTTP_RETRY, HTTP_TIMEOUT, HttpHumans, IDEMPOTENCY_HEADER};

/// The MCP protocol revisions the MCP client speaks: the latest first, then the legacy
/// one it requests in `initialize`.
pub const MCP_PROTOCOL_VERSIONS: [&str; 2] = [mcp::MODERN_VERSION, mcp::LEGACY_VERSION];
