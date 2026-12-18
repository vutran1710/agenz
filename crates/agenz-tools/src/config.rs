//! The configuration a [`ConfigHost`](crate::ConfigHost) is built from: the `tools` and
//! `handlers` sections of the server config, already `$env`-resolved. (People are
//! declared in the agent file, under `humans:`.)
//!
//! ```yaml
//! tools:
//!   lookup_invoice:
//!     http: { method: POST, url: "https://billing.internal/lookup", timeout: 5s }
//!   search_docs:
//!     mcp: { server: "https://docs-mcp.internal/mcp", tool: search }
//! handlers:
//!   load_customer:
//!     http: { url: "https://crm.internal/agenz/load_customer" }
//! ```

use agenz_model::Dur;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// Tools and handlers for server mode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolsConfig {
    /// Tool name -> where it is served.
    #[serde(default)]
    pub tools: IndexMap<String, ToolSource>,
    /// `custom` step handler name -> where it is served.
    #[serde(default)]
    pub handlers: IndexMap<String, HandlerSource>,
}

/// Where a tool is served.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolSource {
    /// An HTTP endpoint that takes the tool input as JSON and returns the output as JSON.
    Http(HttpTarget),
    /// A tool on a remote MCP server (Streamable HTTP).
    Mcp(McpTarget),
}

/// Where a `custom` step handler is served.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HandlerSource {
    /// An HTTP endpoint that takes `{ state, input, run_id }` and returns a state patch.
    Http(HttpTarget),
}

fn default_method() -> String {
    "POST".to_string()
}

/// An HTTP endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpTarget {
    /// `POST` (default), `PUT`, `PATCH`, `DELETE` send the input as a JSON body; `GET`
    /// sends the input's top-level scalars as the query string.
    #[serde(default = "default_method")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    /// Per-call timeout; the step deadline still applies when it is sooner.
    #[serde(default)]
    pub timeout: Option<Dur>,
}

impl HttpTarget {
    pub fn post(url: impl Into<String>) -> Self {
        HttpTarget { method: default_method(), url: url.into(), headers: IndexMap::new(), timeout: None }
    }
}

/// A tool on an MCP server reached over Streamable HTTP.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpTarget {
    /// The server's MCP endpoint URL, for example `https://docs.internal/mcp`.
    pub server: String,
    /// The tool's name on that server.
    pub tool: String,
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    #[serde(default)]
    pub timeout: Option<Dur>,
}
