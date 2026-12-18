//! [`ConfigHost`]: the `Host` of server mode, built from the `provide:` block.

use std::fmt;

use agenz_model::{
    AskRequest, Channel, ChatRequest, ChatResponse, GatewayError, HostError, PersonDecl, SayRequest, Value,
    channel_kind, json,
};
use agenz_ports::{Cx, Host, HumanChannel, HumanReply, Registry, StateView, ToolSignature, async_trait};
use indexmap::IndexMap;
use reqwest::Method;

use crate::config::{PersonSource, ProvideConfig};
use crate::error::{ConfigError, ConfigErrors};
use crate::file::{McpConfig, http_runner, mcp_config};
use crate::http::guarded;
use crate::human::HttpChannel;
use crate::mcp::{McpClient, McpTool};
use crate::request::{self, Request};
use crate::retry::Failure;

enum Runner {
    Http(Request),
    Mcp(McpTool),
}

struct Tool {
    runner: Runner,
    description: Option<String>,
    input_schema: Option<Value>,
}

enum Person {
    Pause,
    /// The person as the `http` channel sees them, with the config from `provide:`.
    Http(PersonDecl),
}

/// A [`Host`] whose tools, `run:` handlers and people come from the server config's
/// `provide:` block ([`ProvideConfig`]).
///
/// * Tools: `http` sends the input as JSON (for `GET`, as the query string); `mcp` calls
///   one tool on an MCP server over Streamable HTTP (2026-07-28 and 2025-xx eras). The
///   result is the 2xx body (JSON, else text) or the MCP tool result.
/// * Handlers: `http` POSTs `{input, state, context, run_id}` (`input` is the step's
///   `with:` value); the 2xx body is the step's result (JSON, else text; empty is
///   `null`).
/// * People: `pause` defers (the run pauses); `http` is the `http` channel with this
///   config. A person `provide:` does not name is deferred too, so [`Host::registry`]
///   lists only the provided ones and the caller routes the rest to their channels.
/// * Custom gateways are not available.
///
/// Each call is one attempt, bounded by the target's own `timeout` and the step's
/// deadline, and stops when the context is cancelled. A tool's `timeout` and `retries`
/// from the agent file are the caller's to apply around [`Host::call_tool`] (see
/// [`CallPolicy`](crate::CallPolicy)). Every request carries `traceparent` (when
/// tracing is on), `X-Agenz-Run-Id` and `X-Agenz-Step`.
pub struct ConfigHost {
    http: reqwest::Client,
    tools: IndexMap<String, Tool>,
    handlers: IndexMap<String, Request>,
    people: IndexMap<String, Person>,
    mcp: McpClient,
    channel: HttpChannel,
}

impl fmt::Debug for ConfigHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigHost")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .field("handlers", &self.handlers.keys().collect::<Vec<_>>())
            .field("people", &self.people.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl ConfigHost {
    /// Check every target and build the host. Every problem is reported, each at
    /// `provide.<section>.<name>.<kind>`.
    pub fn new(cfg: ProvideConfig) -> Result<Self, ConfigErrors> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ConfigErrors::one("provide", format!("could not build the HTTP client: {e}")))?;
        let channel = HttpChannel::new().map_err(|e| ConfigErrors::one("provide", e))?;
        let mut errors: Vec<ConfigError> = Vec::new();
        let mut report = |at: String, problems: Vec<String>| {
            errors.extend(problems.into_iter().map(|m| ConfigError::new(&at, m)));
        };

        let mut tools = IndexMap::new();
        for (name, src) in &cfg.tools {
            let mut problems = vec![];
            let (kind, runner) = match (&src.http, &src.mcp) {
                (Some(h), None) => ("http", http_runner(h, &mut problems).map(Runner::Http)),
                (None, Some(m)) => (
                    "mcp",
                    match mcp_config(m, None, &mut problems) {
                        Some(McpConfig::Http(t)) => Some(Runner::Mcp(t)),
                        _ => None,
                    },
                ),
                _ => {
                    problems.push("give one of `http` and `mcp`".into());
                    ("", None)
                }
            };
            match runner {
                Some(runner) if problems.is_empty() => {
                    let t =
                        Tool { runner, description: src.description.clone(), input_schema: src.input_schema.clone() };
                    tools.insert(name.clone(), t);
                }
                _ => {
                    let at = if kind.is_empty() {
                        format!("provide.tools.{name}")
                    } else {
                        format!("provide.tools.{name}.{kind}")
                    };
                    report(at, problems);
                }
            }
        }

        let mut handlers = IndexMap::new();
        for (name, src) in &cfg.handlers {
            let mut problems = vec![];
            match http_runner(&src.http, &mut problems) {
                Some(r) if r.method == Method::GET => {
                    report(
                        format!("provide.handlers.{name}.http"),
                        vec![
                            "a handler receives its input and the state as a JSON body; use POST, PUT or PATCH".into(),
                        ],
                    );
                }
                Some(r) if problems.is_empty() => {
                    handlers.insert(name.clone(), r);
                }
                _ => report(format!("provide.handlers.{name}.http"), problems),
            }
        }

        let mut people = IndexMap::new();
        for (name, src) in &cfg.people {
            match src {
                PersonSource::Pause => {
                    people.insert(name.clone(), Person::Pause);
                }
                PersonSource::Http(config) => {
                    let person = PersonDecl {
                        name: name.clone(),
                        channel: Channel {
                            kind: channel_kind::HTTP.into(),
                            config_src: config.clone(),
                            config: config.clone(),
                        },
                        implicit: false,
                    };
                    match channel.check(&person) {
                        Ok(()) => {
                            people.insert(name.clone(), Person::Http(person));
                        }
                        Err(e) => report(format!("provide.people.{name}.http"), vec![e]),
                    }
                }
            }
        }

        if !errors.is_empty() {
            return Err(ConfigErrors(errors));
        }
        Ok(ConfigHost { mcp: McpClient::new(http.clone()), http, tools, handlers, people, channel })
    }
}

fn failure(f: Failure) -> HostError {
    match f {
        Failure::Retry(e) | Failure::Final(e) => e,
    }
}

#[async_trait]
impl Host for ConfigHost {
    fn registry(&self) -> Registry {
        Registry {
            tools: self
                .tools
                .iter()
                .map(|(n, t)| ToolSignature {
                    name: n.clone(),
                    params: None,
                    description: t.description.clone(),
                    input_schema: t.input_schema.clone(),
                })
                .collect(),
            handlers: self.handlers.keys().cloned().collect(),
            people: self.people.keys().cloned().collect(),
            adapters: Vec::new(),
        }
    }

    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        let Some(tool) = self.tools.get(name) else {
            return Err(HostError::NotRegistered { what: "tool".into(), name: name.into() });
        };
        let what = format!("tool `{name}`");
        match &tool.runner {
            Runner::Http(r) => {
                tracing::debug!(tool = name, method = %r.method, "calling a provided HTTP tool");
                let req = r.input(&self.http, &input, cx, &what)?;
                guarded(cx, r.timeout, async { request::send_for_result(&what, req).await.map_err(failure) }).await
            }
            Runner::Mcp(t) => {
                tracing::debug!(tool = name, mcp_tool = %t.tool, "calling a provided MCP tool");
                guarded(cx, t.timeout, self.mcp.call(t, &what, input, cx)).await
            }
        }
    }

    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError> {
        let Some(r) = self.handlers.get(name) else {
            return Err(HostError::NotRegistered { what: "handler".into(), name: name.into() });
        };
        let what = format!("handler `{name}`");
        tracing::debug!(handler = name, "calling a provided HTTP handler");
        let body = json!({ "input": input, "state": state.state, "context": state.context, "run_id": state.run_id });
        let req = r.json(&self.http, &body, cx);
        guarded(cx, r.timeout, async { request::send_for_result(&what, req).await.map_err(failure) }).await
    }

    async fn ask_person(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        match self.people.get(&person.name) {
            Some(Person::Http(p)) => self.channel.ask(p, request, cx).await,
            Some(Person::Pause) | None => Ok(HumanReply::Defer),
        }
    }

    async fn tell_person(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        match self.people.get(&person.name) {
            Some(Person::Http(p)) => self.channel.say(p, request, cx).await,
            Some(Person::Pause) | None => Ok(()),
        }
    }

    async fn custom_llm(&self, gateway: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("gateway `{gateway}`: custom gateways are not available in server mode")))
    }
}
