//! [`ConfigHost`]: the `Host` of server mode, built from [`ToolsConfig`].

use std::fmt;

use agenz_model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, StatePatch, Value};
use agenz_ports::{Cx, Host, HumanReply, Registry, StateView, ToolSignature, async_trait};
use indexmap::IndexMap;
use reqwest::Method;

use crate::config::{HandlerSource, ToolSource, ToolsConfig};
use crate::http::{Endpoint, add_query, guarded, header_map, parse_url, request_headers, send_for_json};
use crate::mcp::{McpClient, McpTool};

#[derive(Debug)]
enum Tool {
    Http(Endpoint),
    Mcp(McpTool),
}

/// A [`Host`] whose tools and handlers come from configuration (server mode).
///
/// * HTTP tools send the input as JSON (or, for `GET`, as the query string) and return
///   the JSON response.
/// * MCP tools call one tool on a remote MCP server over Streamable HTTP, speaking both
///   the 2026-07-28 and the 2025-xx protocol eras.
/// * HTTP handlers receive `{ state, input, run_id }` and return a state patch.
/// * It answers no asks: they pause the run, unless the person has an `http` channel.
/// * Custom LLM adapters are not available.
///
/// Every request carries `traceparent` (when tracing is on), `X-Agenz-Run-Id` and
/// `X-Agenz-Step`, is bounded by the sooner of the target's timeout and the step
/// deadline, and stops when the context is cancelled.
pub struct ConfigHost {
    http: reqwest::Client,
    tools: IndexMap<String, Tool>,
    handlers: IndexMap<String, Endpoint>,
    mcp: McpClient,
}

impl fmt::Debug for ConfigHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigHost")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("handlers", &self.handlers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl ConfigHost {
    /// Validate the configuration (URLs, methods, headers) and build the
    /// host. Every problem is reported, joined by `; `.
    pub fn new(cfg: ToolsConfig) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("could not build the HTTP client: {e}"))?;
        let mut errors: Vec<String> = Vec::new();

        let mut tools = IndexMap::new();
        for (name, src) in &cfg.tools {
            let built = match src {
                ToolSource::Http(t) => {
                    Endpoint::new(&t.method, &t.url, &t.headers, t.timeout.map(|d| d.duration())).map(Tool::Http)
                }
                ToolSource::Mcp(t) => (|| {
                    if t.tool.trim().is_empty() {
                        return Err("`tool` must name the tool on the MCP server".to_string());
                    }
                    let url = parse_url(&t.server)?;
                    let headers = header_map(&t.headers)?;
                    Ok(Tool::Mcp(McpTool::new(url, t.tool.clone(), headers, t.timeout.map(|d| d.duration()))))
                })(),
            };
            match built {
                Ok(tool) => {
                    tools.insert(name.clone(), tool);
                }
                Err(e) => errors.push(format!("tools.{name}: {e}")),
            }
        }

        let mut handlers = IndexMap::new();
        for (name, src) in &cfg.handlers {
            let HandlerSource::Http(t) = src;
            match Endpoint::new(&t.method, &t.url, &t.headers, t.timeout.map(|d| d.duration())) {
                Ok(ep) if ep.method == Method::GET => {
                    errors.push(format!(
                        "handlers.{name}: a handler receives the state as a JSON body; use POST, PUT or PATCH"
                    ));
                }
                Ok(ep) => {
                    handlers.insert(name.clone(), ep);
                }
                Err(e) => errors.push(format!("handlers.{name}: {e}")),
            }
        }

        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(ConfigHost { mcp: McpClient::new(http.clone()), http, tools, handlers })
    }

    async fn http_tool(&self, ep: &Endpoint, what: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        let headers = request_headers(&ep.headers, cx, "application/json");
        let req = if ep.method == Method::GET {
            let mut url = ep.url.clone();
            add_query(&mut url, &input, what)?;
            self.http.get(url).headers(headers)
        } else {
            self.http.request(ep.method.clone(), ep.url.clone()).headers(headers).json(&input)
        };
        send_for_json(what, req).await
    }
}

#[async_trait]
impl Host for ConfigHost {
    fn registry(&self) -> Registry {
        Registry {
            tools: self.tools.keys().map(|n| ToolSignature { name: n.clone(), params: None }).collect(),
            handlers: self.handlers.keys().cloned().collect(),
            humans: Vec::new(),
            adapters: Vec::new(),
        }
    }

    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        let Some(tool) = self.tools.get(name) else {
            return Err(HostError::NotRegistered { what: "tool".into(), name: name.into() });
        };
        let what = format!("tool `{name}`");
        match tool {
            Tool::Http(ep) => {
                tracing::debug!(tool = name, method = %ep.method, "calling HTTP tool");
                guarded(cx, ep.timeout, self.http_tool(ep, &what, input, cx)).await
            }
            Tool::Mcp(t) => {
                tracing::debug!(tool = name, mcp_tool = %t.tool, "calling MCP tool");
                guarded(cx, t.timeout, self.mcp.call(t, &what, input, cx)).await
            }
        }
    }

    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError> {
        let Some(ep) = self.handlers.get(handler) else {
            return Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() });
        };
        let what = format!("handler `{handler}`");
        tracing::debug!(handler, "calling HTTP handler");
        let req = self
            .http
            .request(ep.method.clone(), ep.url.clone())
            .headers(request_headers(&ep.headers, cx, "application/json"))
            .json(&view);
        let out = guarded(cx, ep.timeout, send_for_json(&what, req)).await?;
        StatePatch::from_value(out).map_err(|e| HostError::failed(format!("{what}: {e}")))
    }

    async fn ask_human(&self, _request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }

    async fn custom_llm(&self, _handler: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config("custom adapters are not available in server mode".into()))
    }
}
