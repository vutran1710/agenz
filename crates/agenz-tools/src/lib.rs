//! The `Host` of server mode, built from configuration.
//!
//! `agenz serve` has no host code, so tools, `custom` step handlers and human hooks
//! are declared in the server config and served by [`ConfigHost`]:
//!
//! * `tools.<name>.http`: an HTTP endpoint taking the tool input as JSON.
//! * `tools.<name>.mcp`: a tool on a remote MCP server (Streamable HTTP, both the
//!   2026-07-28 and the 2025-xx protocol eras).
//! * `handlers.<name>.http`: an HTTP endpoint taking `{ state, input, run_id }` and
//!   returning a state patch.
//! * `hooks.<name>`: `defer`, or `{ webhook: { url } }` to notify a URL and then defer.
//!   Unconfigured hook names resolve to `default_hook` (`defer`).

mod config;
mod host;
mod http;
mod mcp;

pub use config::{HandlerSource, HookSource, HttpTarget, McpTarget, ToolSource, ToolsConfig, WebhookTarget};
pub use host::{ConfigHost, DEFAULT_WEBHOOK_TIMEOUT, DEFER_HOOK};

/// The MCP protocol revisions the MCP client speaks: the latest first, then the legacy
/// one it requests in `initialize`.
pub const MCP_PROTOCOL_VERSIONS: [&str; 2] = [mcp::MODERN_VERSION, mcp::LEGACY_VERSION];
