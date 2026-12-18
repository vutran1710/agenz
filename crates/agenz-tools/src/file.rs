//! [`FileTools`]: the tools an agent file says how to run (`command`, `http`, `mcp`).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use agenz_model::{HostError, Map, Program, ToolDecl, ToolRunner, Value};
use agenz_ports::Cx;
use indexmap::IndexMap;

use crate::command::{CommandSpec, EnvLookup, process_env};
use crate::error::{ConfigError, ConfigErrors};
use crate::http::{header_map, parse_url};
use crate::mcp::{McpClient, McpTool};
use crate::mcp_stdio::StdioServer;
use crate::request::{self, Request};
use crate::retry::{CallPolicy, Failure};

/// Options of [`FileTools`].
#[derive(Clone)]
pub struct FileToolsOptions {
    /// Whether `command` tools and MCP servers started with `command` may run. Server
    /// mode sets this from `allow_commands` (default `false` there); a tool that needs
    /// it is then a configuration error. Default `true`.
    pub allow_commands: bool,
    /// Where `env:` variables (and `PATH`) come from. Default: the process environment.
    pub env: Option<EnvLookup>,
}

impl Default for FileToolsOptions {
    fn default() -> Self {
        FileToolsOptions { allow_commands: true, env: None }
    }
}

impl fmt::Debug for FileToolsOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileToolsOptions")
            .field("allow_commands", &self.allow_commands)
            .field("env", &self.env.as_ref().map(|_| "custom"))
            .finish()
    }
}

/// How one tool runs.
enum Runner {
    Command(CommandSpec),
    Http(Request),
    McpHttp(McpTool),
    McpStdio { server: Arc<StdioServer>, tool: String },
}

struct FileTool {
    policy: CallPolicy,
    runner: Runner,
}

/// Runs the tools an agent file declares with a runner: `command`, `http` or `mcp`
/// (spec "Tools and the app"). Tools declared `{}` are the app's, and not here.
///
/// * `command: [program, args...]`: started with no shell, in `cwd` (default the agent's
///   folder; relative to it). A program path with a `/` is relative to the agent's
///   folder; a bare name is looked up on `PATH`. The environment is cleared: the program
///   gets `PATH` (the agent environment's, else the process's) and the variables listed
///   in `env`, nothing else. The input goes in as
///   JSON on stdin; stdout is the result (JSON when it parses, else the text without its
///   final newline; nothing is `null`). A non-zero exit is a tool error with the end of
///   stderr. On timeout or cancellation the program is killed.
/// * `http: {url, ...}` (or `http: <url>`): the input as a JSON body (default `POST`; with
///   `method: GET`, its top-level scalars as the query string). Takes the options of the
///   `http` channel for people, named like `requests`' keyword arguments: `method`,
///   `params`, `headers`, `cookies`, `auth`, `timeout`, `allow_redirects`, `verify`,
///   `cert`, `proxies`. A 2xx body is the result (JSON when it parses, else text; empty
///   is `null`); any other status is a tool error.
/// * `mcp: {server: <url>, tool, headers?, timeout?}`: a tool on an MCP server over
///   Streamable HTTP. `mcp: {command: [...], tool, cwd?, env?}`: an MCP server started
///   locally over stdio, once per agent (on the first call), shared by the tools that
///   name the same command, restarted if it exits.
///
/// Each call is bounded by the tool's `timeout` and repeated up to `retries` times (see
/// [`CallPolicy`]), within the step's deadline, and stops when `cx.cancel` fires. The
/// engine must not apply `timeout` and `retries` again to these tools. Retried: a
/// non-zero exit, a timeout, a dropped connection, HTTP 408, 429 and 5xx, MCP errors;
/// never cancellation or another HTTP status.
///
/// Every request carries `traceparent` (when tracing is on), `X-Agenz-Run-Id` and
/// `X-Agenz-Step`.
pub struct FileTools {
    tools: IndexMap<String, FileTool>,
    http: reqwest::Client,
    mcp: McpClient,
    env: EnvLookup,
}

impl fmt::Debug for FileTools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileTools").field("tools", &self.tools.keys().collect::<Vec<_>>()).finish_non_exhaustive()
    }
}

impl FileTools {
    /// The runnable tools of `program`, whose file is in `folder`.
    pub fn new(program: &Program, folder: impl AsRef<Path>) -> Result<Self, ConfigErrors> {
        Self::from_tools(program.tools.values(), folder, FileToolsOptions::default())
    }

    /// [`new`](Self::new) with options.
    pub fn with_options(
        program: &Program,
        folder: impl AsRef<Path>,
        options: FileToolsOptions,
    ) -> Result<Self, ConfigErrors> {
        Self::from_tools(program.tools.values(), folder, options)
    }

    /// From tool declarations: every one with a runner is checked and prepared (app
    /// tools are skipped). Every problem is reported, each at `tools.<name>.<runner>`.
    pub fn from_tools<'a>(
        decls: impl IntoIterator<Item = &'a ToolDecl>,
        folder: impl AsRef<Path>,
        options: FileToolsOptions,
    ) -> Result<Self, ConfigErrors> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ConfigErrors::one("tools", format!("could not build the HTTP client: {e}")))?;
        let folder = std::path::absolute(folder.as_ref())
            .map_err(|e| ConfigErrors::one("tools", format!("cannot resolve the agent's folder: {e}")))?;
        let env = options.env.clone().unwrap_or_else(process_env);
        let mut servers: HashMap<CommandSpec, Arc<StdioServer>> = HashMap::new();
        let mut errors = vec![];
        let mut tools = IndexMap::new();
        for decl in decls {
            let word = match decl.runner {
                ToolRunner::App => continue,
                ToolRunner::Command => "command",
                ToolRunner::Http => "http",
                ToolRunner::Mcp => "mcp",
            };
            let at = format!("tools.{}.{word}", decl.name);
            let mut problems = vec![];
            let runner = match decl.runner {
                ToolRunner::App => continue,
                ToolRunner::Command if !options.allow_commands => {
                    problems.push("commands are not allowed here (the server config's `allow_commands`)".into());
                    None
                }
                ToolRunner::Command => command_config(&decl.config, &mut problems)
                    .and_then(|o| CommandSpec::parse(&o, &folder, &mut problems))
                    .map(Runner::Command),
                ToolRunner::Http => http_runner(&decl.config, &mut problems).map(Runner::Http),
                ToolRunner::Mcp => match mcp_config(&decl.config, Some(&folder), &mut problems) {
                    Some(McpConfig::Stdio { .. }) if !options.allow_commands => {
                        problems.push(
                            "MCP servers started with `command` are not allowed here (the server config's `allow_commands`)"
                                .into(),
                        );
                        None
                    }
                    Some(McpConfig::Stdio { spec, tool }) => {
                        let server = servers
                            .entry(spec.clone())
                            .or_insert_with(|| Arc::new(StdioServer::new(spec, env.clone())));
                        Some(Runner::McpStdio { server: server.clone(), tool })
                    }
                    Some(McpConfig::Http(t)) => Some(Runner::McpHttp(t)),
                    None => None,
                },
            };
            match runner {
                Some(runner) if problems.is_empty() => {
                    tools.insert(decl.name.clone(), FileTool { policy: CallPolicy::of(decl), runner });
                }
                _ => errors.extend(problems.into_iter().map(|m| ConfigError::new(&at, m))),
            }
        }
        if !errors.is_empty() {
            return Err(ConfigErrors(errors));
        }
        Ok(FileTools { tools, mcp: McpClient::new(http.clone()), http, env })
    }

    /// Whether this runs the tool `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// The tools this runs, in file order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// Call the tool `name` with `input`, under its `timeout` and `retries`.
    pub async fn call(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        let Some(tool) = self.tools.get(name) else {
            return Err(HostError::NotRegistered { what: "tool".into(), name: name.into() });
        };
        let what = format!("tool `{name}`");
        tracing::debug!(tool = name, "calling a tool from the agent file");
        tool.policy.run_classified(cx, &what, |acx| self.attempt(&tool.runner, &input, &what, acx)).await
    }

    async fn attempt(&self, runner: &Runner, input: &Value, what: &str, cx: Cx) -> Result<Value, Failure> {
        match runner {
            Runner::Command(spec) => spec.run(&self.env, input, what).await,
            Runner::Http(r) => {
                let req = r.input(&self.http, input, &cx, what).map_err(Failure::Final)?;
                let req = match r.timeout {
                    Some(t) => req.timeout(t),
                    None => req,
                };
                request::send_for_result(what, req).await
            }
            Runner::McpHttp(_) | Runner::McpStdio { .. } if !(input.is_object() || input.is_null()) => {
                Err(Failure::Final(HostError::failed(format!(
                    "{what}: MCP tool arguments must be an object, found {}",
                    agenz_model::json::kind_name(input)
                ))))
            }
            Runner::McpHttp(t) => {
                let call = self.mcp.call(t, what, input.clone(), &cx);
                let out = match t.timeout {
                    Some(d) => tokio::time::timeout(d, call).await.unwrap_or(Err(HostError::Timeout)),
                    None => call.await,
                };
                out.map_err(Failure::from)
            }
            Runner::McpStdio { server, tool } => server.call(tool, input.clone(), what).await.map_err(Failure::from),
        }
    }
}

/// `command:` config: `{command, cwd?, env?}`, or the argv list alone.
fn command_config(config: &Value, problems: &mut Vec<String>) -> Option<Map<String, Value>> {
    match config {
        Value::Object(o) => {
            for k in o.keys().filter(|k| !["command", "cwd", "env"].contains(&k.as_str())) {
                problems.push(format!("unknown option `{k}` (it takes command, cwd, env)"));
            }
            Some(o.clone())
        }
        Value::Array(_) | Value::String(_) => Some([("command".to_string(), config.clone())].into_iter().collect()),
        Value::Null => {
            problems.push("the tool's config is missing (was the program loaded from a file?)".into());
            None
        }
        _ => {
            problems.push("expected `command: [program, arg, ...]`".into());
            None
        }
    }
}

/// An `http:` tool or handler target.
pub(crate) fn http_runner(config: &Value, problems: &mut Vec<String>) -> Option<Request> {
    let o = request::options(config).map_err(|e| problems.push(e)).ok()?;
    Request::parse(&o, &[], problems)
}

pub(crate) enum McpConfig {
    Http(McpTool),
    Stdio { spec: CommandSpec, tool: String },
}

/// An `mcp:` target: `{server, tool, headers?, timeout?}`, or with `folder`,
/// `{command, tool, cwd?, env?}`.
pub(crate) fn mcp_config(config: &Value, folder: Option<&Path>, problems: &mut Vec<String>) -> Option<McpConfig> {
    let Value::Object(o) = config else {
        problems.push("expected `{ server: <url>, tool: <name> }` or `{ command: [...], tool: <name> }`".into());
        return None;
    };
    let before = problems.len();
    let tool = match o.get("tool") {
        Some(Value::String(t)) if !t.trim().is_empty() => t.clone(),
        _ => {
            problems.push("`tool` must name the tool on the MCP server".into());
            String::new()
        }
    };
    let out = match (o.get("server"), o.get("command"), folder) {
        (Some(_), Some(_), _) => {
            problems.push("give `server` (a URL) or `command` (a program to start), not both".into());
            None
        }
        (Some(server), None, _) => {
            for k in o.keys().filter(|k| !["server", "tool", "headers", "timeout"].contains(&k.as_str())) {
                problems.push(format!("unknown option `{k}` (with `server` it takes tool, headers, timeout)"));
            }
            let url = match server {
                Value::String(s) => parse_url(s).map_err(|e| problems.push(e)).ok(),
                _ => {
                    problems.push("`server` must be the MCP endpoint's URL".into());
                    None
                }
            };
            let headers = match o.get("headers") {
                None => Some(IndexMap::new()),
                Some(Value::Object(h)) => {
                    let mut out = IndexMap::new();
                    for (k, v) in h {
                        match v {
                            Value::String(s) => {
                                out.insert(k.clone(), s.clone());
                            }
                            _ => problems.push(format!("`headers.{k}` must be a string")),
                        }
                    }
                    Some(out)
                }
                Some(_) => {
                    problems.push("`headers` must be a mapping".into());
                    None
                }
            };
            let headers = headers.and_then(|h| header_map(&h).map_err(|e| problems.push(e)).ok());
            let timeout = match o.get("timeout") {
                None => None,
                Some(v) => request::duration(v).map_err(|e| problems.push(format!("`timeout`: {e}"))).ok(),
            };
            match (url, headers) {
                (Some(url), Some(headers)) => Some(McpConfig::Http(McpTool::new(url, tool.clone(), headers, timeout))),
                _ => None,
            }
        }
        (None, Some(_), Some(folder)) => {
            for k in o.keys().filter(|k| !["command", "tool", "cwd", "env"].contains(&k.as_str())) {
                problems.push(format!("unknown option `{k}` (with `command` it takes tool, cwd, env)"));
            }
            CommandSpec::parse(o, folder, problems).map(|spec| McpConfig::Stdio { spec, tool: tool.clone() })
        }
        (None, Some(_), None) => {
            problems
                .push("MCP servers started with `command` belong in the agent file; here give the `server` URL".into());
            None
        }
        (None, None, _) => {
            problems.push("give `server` (the MCP endpoint's URL) or `command` (a program to start)".into());
            None
        }
    };
    if problems.len() > before { None } else { out }
}
