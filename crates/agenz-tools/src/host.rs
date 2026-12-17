//! [`ConfigHost`]: the `Host` of server mode, built from [`ToolsConfig`].

use std::fmt;
use std::time::Duration;

use agenz_model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, StatePatch, Value};
use agenz_ports::{Cx, Host, HumanReply, Registry, StateView, ToolSignature, async_trait};
use indexmap::IndexMap;
use reqwest::Method;

use crate::config::{HandlerSource, HookSource, ToolSource, ToolsConfig};
use crate::http::{
    Endpoint, add_query, guarded, header_map, parse_url, request_headers, send_for_json, status_error, transport_error,
};
use crate::mcp::{McpClient, McpTool};

/// The hook every unconfigured hook name resolves to, unless `default_hook` says otherwise.
pub const DEFER_HOOK: &str = "defer";

/// Webhook timeout when the target sets none.
pub const DEFAULT_WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
enum Tool {
    Http(Endpoint),
    Mcp(McpTool),
}

#[derive(Clone, Debug)]
enum Hook {
    Defer,
    Webhook(Endpoint),
}

/// A [`Host`] whose tools, handlers and hooks come from configuration (server mode).
///
/// * HTTP tools send the input as JSON (or, for `GET`, as the query string) and return
///   the JSON response.
/// * MCP tools call one tool on a remote MCP server over Streamable HTTP, speaking both
///   the 2026-07-28 and the 2025-xx protocol eras.
/// * HTTP handlers receive `{ state, input, run_id }` and return a state patch.
/// * Hooks defer; a `webhook` hook first POSTs the `AskRequest` to its URL. Hook names
///   that are not configured resolve to `default_hook` (`defer`), so an `ask` never
///   fails for want of a hook.
/// * Custom LLM adapters are not available.
///
/// Every request carries `traceparent` (when tracing is on), `X-Agenz-Run-Id` and
/// `X-Agenz-Step`, is bounded by the sooner of the target's timeout and the step
/// deadline, and stops when the context is cancelled.
pub struct ConfigHost {
    http: reqwest::Client,
    tools: IndexMap<String, Tool>,
    handlers: IndexMap<String, Endpoint>,
    hooks: IndexMap<String, Hook>,
    default_hook: Hook,
    mcp: McpClient,
}

impl fmt::Debug for ConfigHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigHost")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("handlers", &self.handlers.keys().collect::<Vec<_>>())
            .field("hooks", &self.hooks.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl ConfigHost {
    /// Validate the configuration (URLs, methods, headers, hook names) and build the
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

        let mut hooks = IndexMap::new();
        for (name, src) in &cfg.hooks {
            match src {
                HookSource::Defer => {
                    hooks.insert(name.clone(), Hook::Defer);
                }
                HookSource::Webhook(_) if name == DEFER_HOOK => {
                    errors.push("hooks.defer: the built-in `defer` hook cannot be redefined".to_string());
                }
                HookSource::Webhook(t) => {
                    let timeout = t.timeout.map(|d| d.duration()).or(Some(DEFAULT_WEBHOOK_TIMEOUT));
                    match Endpoint::new("POST", &t.url, &t.headers, timeout) {
                        Ok(ep) => {
                            hooks.insert(name.clone(), Hook::Webhook(ep));
                        }
                        Err(e) => errors.push(format!("hooks.{name}: {e}")),
                    }
                }
            }
        }

        let default_hook = match cfg.default_hook.as_deref().map(str::trim) {
            None | Some(DEFER_HOOK) => Hook::Defer,
            Some(name) => match hooks.get(name) {
                Some(h) => h.clone(),
                None if cfg.hooks.contains_key(name) => Hook::Defer, // already reported
                None => {
                    errors.push(format!("default_hook: `{name}` is neither `defer` nor a configured hook"));
                    Hook::Defer
                }
            },
        };

        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(ConfigHost { mcp: McpClient::new(http.clone()), http, tools, handlers, hooks, default_hook })
    }

    fn hook(&self, name: &str) -> &Hook {
        if name == DEFER_HOOK {
            return &Hook::Defer;
        }
        self.hooks.get(name).unwrap_or(&self.default_hook)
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

    async fn notify(&self, ep: &Endpoint, what: &str, request: &AskRequest, cx: &Cx) -> Result<(), HostError> {
        let resp = self
            .http
            .post(ep.url.clone())
            .headers(request_headers(&ep.headers, cx, "application/json"))
            .json(request)
            .send()
            .await
            .map_err(|e| transport_error(what, e))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
            return Err(status_error(what, status, &body));
        }
        Ok(())
    }
}

#[async_trait]
impl Host for ConfigHost {
    fn registry(&self) -> Registry {
        let mut hooks = vec![DEFER_HOOK.to_string()];
        hooks.extend(self.hooks.keys().filter(|k| k.as_str() != DEFER_HOOK).cloned());
        Registry {
            tools: self.tools.keys().map(|n| ToolSignature { name: n.clone(), params: None }).collect(),
            handlers: self.handlers.keys().cloned().collect(),
            hooks,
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

    async fn ask_human(&self, hook: &str, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.hook(hook) {
            Hook::Defer => Ok(HumanReply::Defer),
            Hook::Webhook(ep) => {
                let what = format!("webhook of hook `{hook}`");
                match guarded(cx, ep.timeout, self.notify(ep, &what, request, cx)).await {
                    Ok(()) => tracing::debug!(hook, ask = %request.key, "webhook notified"),
                    Err(HostError::Cancelled) => return Err(HostError::Cancelled),
                    Err(e) => tracing::warn!(
                        hook,
                        run_id = %request.run_id,
                        ask = %request.key,
                        error = %e,
                        "webhook notification failed; deferring anyway"
                    ),
                }
                Ok(HumanReply::Defer)
            }
        }
    }

    async fn custom_llm(&self, _handler: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config("custom adapters are not available in server mode".into()))
    }
}
