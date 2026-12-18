//! The server config's `provide:` block: what an embedding app would supply, for the
//! tools, `run:` handlers and people an agent declares as `{}`. Values are already
//! `$env`-resolved when they reach here.
//!
//! ```yaml
//! provide:
//!   tools:
//!     send_email: { http: { url: https://mail.internal/send } }
//!     search_docs:
//!       mcp: { server: https://docs.internal/mcp, tool: search }
//!       description: Search the product docs        # optional, shown to the model
//!       input_schema: { type: object, properties: { q: { type: string } } }   # optional
//!   handlers:
//!     log_conversation: { http: { url: https://crm.internal/log } }
//!   people:
//!     customer: pause
//!     admin: { http: { url: https://ops.internal/approvals } }
//! ```
//!
//! `http` targets take `url` (or are a bare URL) plus the options of the `http` channel
//! for people, named like Python `requests`' keyword arguments: `method`, `params`,
//! `headers`, `cookies`, `auth`, `timeout`, `allow_redirects`, `verify`, `cert`,
//! `proxies`; a person's `http` also takes `retry`. `mcp` takes `{server, tool,
//! headers?, timeout?}` (an MCP server over Streamable HTTP; servers started with
//! `command` belong in the agent file). Every target is checked by
//! [`ConfigHost::new`](crate::ConfigHost::new).

use agenz_model::Value;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// The `provide:` block of the server config.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvideConfig {
    /// Tools declared `{}`, by name.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub tools: IndexMap<String, ToolSource>,
    /// `run:` handlers, by name.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub handlers: IndexMap<String, HandlerSource>,
    /// People, by the name in the agent's `ask:` block (or `user`).
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub people: IndexMap<String, PersonSource>,
}

/// Where a provided tool is served: one of `http` and `mcp`, plus what the model is told
/// about it when the agent file says nothing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSource {
    /// An HTTP endpoint taking the input as JSON; a 2xx body is the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<Value>,
    /// A tool on an MCP server: `{server, tool, headers?, timeout?}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<Value>,
    /// Shown to the model when the agent file has no `description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the arguments, used when the agent file has no `input`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
}

impl ToolSource {
    /// An HTTP tool at `url`.
    pub fn http(url: impl Into<String>) -> Self {
        ToolSource { http: Some(Value::String(url.into())), ..Default::default() }
    }
}

/// Where a provided `run:` handler is served.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandlerSource {
    /// An HTTP endpoint: it gets `{input, state, context, run_id}` as a JSON body, and
    /// its 2xx body is the step's result.
    pub http: Value,
}

/// How a provided person is asked: `pause`, or `{ http: {...} }` (the `http` channel).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonSource {
    /// Nothing is sent; the run pauses until `resume`.
    Pause,
    /// POST the question; the response answers, or the receiver answers through
    /// `resume`.
    Http(Value),
}
