//! `NativeAgent`: one agent file, its registered callbacks and its runs.
//!
//! D-20: JavaScript registers callbacks after `agent(...)` resolves, so the agent is
//! loaded twice. Creating a `NativeAgent` loads the file without the registration check
//! (load and configuration errors surface in `agent(...)`; `get`, `wait` and `cancel`
//! work without any registration). `seal` builds the agent again with the registered
//! names and checks them; runs, streams and resumes need a sealed agent.
//!
//! A run takes `{"input": <text>, "context": {...}}` (JSON): `$input` and `$context`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::channel_kind;
use agenz::ports::{Registry, ToolSignature};
use agenz::{Agent, AgentBuilder, CancellationToken, Checkpoints, RunId, RunInput, RunOptions};
use napi_derive::napi;
use serde_json::{Map, Value, json};

use crate::bridge::{Bridge, DispatchFn, JsHost};
use crate::channel::{NodeChannel, parse_specs};
use crate::errors::{self, agent_error, to_json};
use crate::stream::NativeRunStream;

/// The longest `wait` (the default wall timeout is 30 days).
const MAX_WAIT: Duration = Duration::from_secs(365 * 24 * 3600);

/// A cancellation token the wrapper links to an `AbortSignal`.
#[napi]
#[derive(Default)]
pub struct CancelToken {
    inner: CancellationToken,
}

#[napi]
impl CancelToken {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self::default()
    }

    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    #[napi(getter)]
    pub fn cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

/// `agent(path, options)` options the core needs (`optionsJson`).
#[derive(Default)]
struct Config {
    checkpoints: Option<String>,
    env: Option<HashMap<String, String>>,
    poll_ms: Option<u64>,
}

impl Config {
    fn parse(json: &str) -> napi::Result<Config> {
        let v: Value = serde_json::from_str(json)
            .map_err(|e| errors::raise("Config", format!("invalid options: {e}"), Map::new()))?;
        let bad = |m: &str| errors::raise("Config", m.to_string(), Map::new());
        let mut c = Config::default();
        match v.get("checkpoints") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => c.checkpoints = Some(s.clone()),
            Some(_) => return Err(bad("`checkpoints` must be a store URI string (`memory`, `sqlite:///abs/path.db`)")),
        }
        match v.get("env") {
            None | Some(Value::Null) => {}
            Some(Value::Object(m)) => {
                let mut env = HashMap::new();
                for (k, v) in m {
                    match v {
                        Value::String(s) => {
                            env.insert(k.clone(), s.clone());
                        }
                        _ => return Err(bad(&format!("`env.{k}` must be a string"))),
                    }
                }
                c.env = Some(env);
            }
            Some(_) => return Err(bad("`env` must be an object of strings")),
        }
        match v.get("pollIntervalMs") {
            None | Some(Value::Null) => {}
            Some(n) => match n.as_u64() {
                Some(ms) if ms > 0 => c.poll_ms = Some(ms),
                _ => return Err(bad("`pollIntervalMs` must be a positive integer")),
            },
        }
        Ok(c)
    }
}

/// The agent file and how to build it.
struct Source {
    path: PathBuf,
    config: Config,
}

impl Source {
    fn builder(&self) -> AgentBuilder {
        let mut b = AgentBuilder::from_file(&self.path);
        if let Some(c) = &self.config.checkpoints {
            b = b.checkpoints(Checkpoints::Uri(c.clone()));
        }
        if let Some(env) = &self.config.env {
            b = b.env_map(env.clone());
        }
        if let Some(ms) = self.config.poll_ms {
            b = b.poll_interval(Duration::from_millis(ms));
        }
        b
    }
}

struct Inner {
    source: Source,
    bridge: Arc<Bridge>,
    /// Loaded without the registration check.
    probe: Agent,
    sealed: Mutex<Option<Agent>>,
}

impl Inner {
    fn sealed(&self) -> Option<Agent> {
        self.sealed.lock().ok().and_then(|g| g.clone())
    }

    /// The agent to run: sealed.
    fn runnable(&self) -> napi::Result<Agent> {
        self.sealed().ok_or_else(|| {
            errors::raise(
                "Sealed",
                format!("agent `{}` is not sealed: call check() first", self.probe.program().name),
                Map::new(),
            )
        })
    }

    /// The agent for store reads: sealed when it is, else the probe.
    fn reader(&self) -> Agent {
        self.sealed().unwrap_or_else(|| self.probe.clone())
    }
}

fn strings(v: &Value, key: &str) -> napi::Result<Vec<String>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| errors::internal(format!("registry.{key} holds a non-string")))
            })
            .collect(),
        Some(_) => Err(errors::internal(format!("registry.{key} must be a list"))),
    }
}

/// `registry.tools`: `[{name, description?, inputSchema?}]`.
fn tool_signatures(v: &Value) -> napi::Result<Vec<ToolSignature>> {
    let bad = |m: String| errors::internal(format!("registry.tools: {m}"));
    let items = match v.get("tools") {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(bad("must be a list".into())),
    };
    items
        .iter()
        .map(|t| {
            let name =
                t.get("name").and_then(Value::as_str).ok_or_else(|| bad("an entry has no string `name`".into()))?;
            let description = match t.get("description") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(bad(format!("`{name}`: `description` must be a string"))),
            };
            let input_schema = match t.get("inputSchema") {
                None | Some(Value::Null) => None,
                Some(s @ Value::Object(_)) => Some(s.clone()),
                Some(_) => return Err(bad(format!("`{name}`: `inputSchema` must be an object"))),
            };
            Ok(ToolSignature { name: name.to_string(), params: None, description, input_schema })
        })
        .collect()
}

fn run_id(s: &str) -> napi::Result<RunId> {
    RunId::parse(s).map_err(|m| errors::raise("InvalidRunId", m, Map::new()))
}

fn parse_value(json: &str, what: &str) -> napi::Result<Value> {
    serde_json::from_str(json).map_err(|e| errors::invalid_input(format!("{what} is not JSON: {e}")))
}

/// `{"input": <text>, "context": {...}}`: what a run starts with.
fn parse_input(json: &str) -> napi::Result<RunInput> {
    serde_json::from_str(json).map_err(|e| errors::invalid_input(format!("invalid run input: {e}")))
}

fn parse_answers(json: &str) -> napi::Result<Map<String, Value>> {
    match parse_value(json, "answers")? {
        Value::Object(m) => Ok(m),
        _ => Err(errors::invalid_input("answers must be an object of { askKey: answer }")),
    }
}

fn opt_json<T: serde::Serialize>(v: Option<T>) -> napi::Result<Option<String>> {
    v.map(|r| to_json(&r)).transpose()
}

/// A loaded agent file.
#[napi]
pub struct NativeAgent {
    inner: Arc<Inner>,
}

#[napi]
impl NativeAgent {
    /// Load `path`. `dispatch` receives every host callback (see `bridge`).
    #[napi(constructor, async_runtime)]
    pub fn new(
        path: String,
        options_json: String,
        #[napi(ts_arg_type = "(message: string) => void")] dispatch: DispatchFn,
    ) -> napi::Result<Self> {
        let source = Source { path: PathBuf::from(path), config: Config::parse(&options_json)? };
        let probe = source.builder().skip_registration_check().build().map_err(agent_error)?;
        let inner = Inner { source, bridge: Bridge::new(dispatch), probe, sealed: Mutex::new(None) };
        Ok(NativeAgent { inner: Arc::new(inner) })
    }

    /// The program's name, version, description, requirements, people and load
    /// warnings (JSON). The requirements are `{tools, handlers, people, gateways}`: tools
    /// declared `{}`, `run:` handlers, people declared `{}` and `type: custom` gateways.
    /// `people` is everyone the agent may ask, in file order (`user` without an `ask:`
    /// block): the names JavaScript may answer for.
    #[napi]
    pub fn info(&self) -> napi::Result<String> {
        let a = &self.inner.probe;
        let p = a.program();
        let r = &p.requirements;
        let people: Vec<&String> = p.people.keys().collect();
        to_json(&json!({
            "name": p.name,
            "version": p.version,
            "description": p.description,
            "requirements": { "tools": r.tools, "handlers": r.handlers, "people": r.people, "gateways": r.adapters },
            "people": people,
            "warnings": a.warnings(),
        }))
    }

    /// The agent's flow as a Mermaid flowchart.
    #[napi]
    pub fn graph(&self) -> String {
        agenz::mermaid::graph(self.inner.probe.program())
    }

    /// The people reached through a channel a plugin may serve (`http`, or any kind
    /// besides `{}`, `pause` and `cli`), as a plugin sees them (JSON list of
    /// `{name, channel, config}`, config with `$env` resolved), in file order. The
    /// wrapper runs the plugins' `check` on them before sealing.
    #[napi]
    pub fn channel_people(&self) -> napi::Result<String> {
        let p = self.inner.probe.program();
        let built_in = [channel_kind::APP, channel_kind::PAUSE, channel_kind::CLI];
        let people: Vec<Value> = p
            .people
            .values()
            .filter(|person| !built_in.contains(&person.channel.kind.as_str()))
            .map(|person| person.plugin_view())
            .collect();
        to_json(&people)
    }

    #[napi(getter)]
    pub fn sealed(&self) -> bool {
        self.inner.sealed().is_some()
    }

    /// Build the agent with the callbacks registered in JavaScript and check them.
    /// `registryJson` is `{tools, handlers, people, gateways}`: `tools` a list of
    /// `{name, description?, inputSchema?}`, the others lists of names; plus `channels`:
    /// `[{kind, rejected: {person: message}}]`, the channel kinds plugins serve and what
    /// their `check` rejected (see `channel`).
    #[napi(async_runtime)]
    pub fn seal(&self, registry_json: String) -> napi::Result<()> {
        if self.sealed() {
            return Ok(());
        }
        let v = parse_value(&registry_json, "registry")?;
        let registry = Registry {
            tools: tool_signatures(&v)?,
            handlers: strings(&v, "handlers")?,
            people: strings(&v, "people")?,
            adapters: strings(&v, "gateways")?,
        };
        // The facade's registration check also reports people declared `{}` with no
        // handler (`missing_people`), handlers for people the agent's `ask:` block does
        // not declare (`unknown_people`), and people whose channel kind has no plugin and
        // no handler here (`missing_channels`).
        let specs = parse_specs(&v)?;
        let host = Arc::new(JsHost { bridge: self.inner.bridge.clone(), registry });
        let mut builder = self.inner.source.builder().host(host);
        // The facade asks these people through the plugins (after any person handler
        // for them), reports their check failures, and no longer counts them as missing.
        for spec in specs {
            builder = builder.channel(Arc::new(NodeChannel::new(spec, self.inner.bridge.clone())));
        }
        let agent = builder.build().map_err(agent_error)?;
        let mut g = self.inner.sealed.lock().map_err(|_| errors::internal("agent lock poisoned"))?;
        if g.is_none() {
            *g = Some(agent);
        }
        Ok(())
    }

    /// Run with `inputJson` (`{input, context}`); `token` cancels the run. Resolves
    /// with the RunResult JSON.
    #[napi]
    pub async fn run(&self, input_json: String, token: &CancelToken) -> napi::Result<String> {
        let agent = self.inner.runnable()?;
        let input = parse_input(&input_json)?;
        let opts = RunOptions { cancel: Some(token.inner.clone()), ..Default::default() };
        let r = agent.run_with(input, opts).await.map_err(agent_error)?;
        to_json(&r)
    }

    /// Start a run and stream its events; `token` (also the stream's `cancel`) cancels it.
    #[napi(async_runtime)]
    pub fn stream(&self, input_json: String, token: &CancelToken) -> napi::Result<NativeRunStream> {
        let agent = self.inner.runnable()?;
        let input = parse_input(&input_json)?;
        let opts = RunOptions { cancel: Some(token.inner.clone()), ..Default::default() };
        Ok(NativeRunStream::new(agent.stream_with(input, opts)))
    }

    /// Answer pending asks and continue a paused run.
    #[napi]
    pub async fn resume(
        &self,
        run_id_str: String,
        answers_json: String,
        token: &CancelToken,
        allow_upgrade: bool,
    ) -> napi::Result<String> {
        let agent = self.inner.runnable()?;
        let id = run_id(&run_id_str)?;
        let answers = parse_answers(&answers_json)?;
        let opts = RunOptions { cancel: Some(token.inner.clone()), allow_upgrade, ..Default::default() };
        let r = agent.resume_with(id, answers, opts).await.map_err(agent_error)?;
        to_json(&r)
    }

    /// Resume and stream the events, with the options of `resume`.
    #[napi(async_runtime)]
    pub fn stream_resume(
        &self,
        run_id_str: String,
        answers_json: String,
        token: &CancelToken,
        allow_upgrade: bool,
    ) -> napi::Result<NativeRunStream> {
        let agent = self.inner.runnable()?;
        let id = run_id(&run_id_str)?;
        let answers = parse_answers(&answers_json)?;
        let opts = RunOptions { cancel: Some(token.inner.clone()), allow_upgrade, ..Default::default() };
        Ok(NativeRunStream::new(agent.stream_resume_with(id, answers, opts)))
    }

    /// Cancel a run (running here, or paused in the store).
    #[napi]
    pub async fn cancel(&self, run_id_str: String) -> napi::Result<Option<String>> {
        let id = run_id(&run_id_str)?;
        let r = self.inner.reader().cancel(id).await.map_err(agent_error)?;
        opt_json(r)
    }

    /// The latest stored result, or null.
    #[napi]
    pub async fn get(&self, run_id_str: String) -> napi::Result<Option<String>> {
        let id = run_id(&run_id_str)?;
        let r = self.inner.reader().get(id).await.map_err(agent_error)?;
        opt_json(r)
    }

    /// Wait until the run is terminal or `timeoutMs` passes; the latest result, or null.
    #[napi]
    pub async fn wait(&self, run_id_str: String, timeout_ms: f64) -> napi::Result<Option<String>> {
        let id = run_id(&run_id_str)?;
        let timeout = if timeout_ms.is_finite() && timeout_ms >= 0.0 {
            Duration::from_millis(timeout_ms as u64).min(MAX_WAIT)
        } else {
            MAX_WAIT
        };
        let r = self.inner.reader().wait(id, timeout).await.map_err(agent_error)?;
        opt_json(r)
    }
}

#[cfg(test)]
mod tests {
    use agenz::ports::ToolSignature;
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::{Config, parse_input, tool_signatures};

    #[rstest]
    #[case::empty("{}", None, false, None)]
    #[case::nulls(r#"{"checkpoints":null,"env":null,"pollIntervalMs":null}"#, None, false, None)]
    #[case::checkpoints(r#"{"checkpoints":"sqlite:///tmp/runs.db"}"#, Some("sqlite:///tmp/runs.db"), false, None)]
    #[case::env(r#"{"env":{"A":"b"}}"#, None, true, None)]
    #[case::poll(r#"{"pollIntervalMs":25}"#, None, false, Some(25))]
    fn valid_options(
        #[case] json: &str,
        #[case] checkpoints: Option<&str>,
        #[case] has_env: bool,
        #[case] poll: Option<u64>,
    ) {
        let c = Config::parse(json).unwrap_or_else(|e| panic!("{}", e.reason));
        assert_eq!(c.checkpoints.as_deref(), checkpoints);
        assert_eq!(c.env.is_some(), has_env);
        assert_eq!(c.poll_ms, poll);
    }

    #[rstest]
    #[case::not_json("{")]
    #[case::checkpoints_not_a_string(r#"{"checkpoints":3}"#)]
    #[case::env_not_an_object(r#"{"env":["A"]}"#)]
    #[case::env_value_not_a_string(r#"{"env":{"A":1}}"#)]
    #[case::poll_zero(r#"{"pollIntervalMs":0}"#)]
    #[case::poll_negative(r#"{"pollIntervalMs":-5}"#)]
    #[case::poll_fraction(r#"{"pollIntervalMs":1.5}"#)]
    fn invalid_options_are_config_errors(#[case] json: &str) {
        let Err(e) = Config::parse(json) else { panic!("accepted {json}") };
        assert!(e.reason.contains(r#""code":"Config""#), "{}", e.reason);
    }

    fn sig(name: &str, description: Option<&str>, schema: Option<Value>) -> ToolSignature {
        ToolSignature {
            name: name.into(),
            params: None,
            description: description.map(str::to_string),
            input_schema: schema,
        }
    }

    #[rstest]
    #[case::absent(json!({}), vec![])]
    #[case::null(json!({ "tools": null }), vec![])]
    #[case::name_only(json!({ "tools": [{ "name": "send" }] }), vec![sig("send", None, None)])]
    #[case::nulls(json!({ "tools": [{ "name": "send", "description": null, "inputSchema": null }] }), vec![sig("send", None, None)])]
    #[case::described(
        json!({ "tools": [{ "name": "send", "description": "Email", "inputSchema": { "type": "object" } }] }),
        vec![sig("send", Some("Email"), Some(json!({ "type": "object" })))]
    )]
    fn tool_signatures_parse(#[case] registry: Value, #[case] want: Vec<ToolSignature>) {
        assert_eq!(tool_signatures(&registry).unwrap_or_else(|e| panic!("{}", e.reason)), want);
    }

    #[rstest]
    #[case::not_a_list(json!({ "tools": { "name": "send" } }), "must be a list")]
    #[case::no_name(json!({ "tools": [{}] }), "no string `name`")]
    #[case::description_not_a_string(json!({ "tools": [{ "name": "send", "description": 3 }] }), "`description` must be a string")]
    #[case::schema_not_an_object(json!({ "tools": [{ "name": "send", "inputSchema": "x" }] }), "`inputSchema` must be an object")]
    fn bad_tool_signatures_are_internal_errors(#[case] registry: Value, #[case] message: &str) {
        let Err(e) = tool_signatures(&registry) else { panic!("accepted {registry}") };
        assert!(e.reason.contains(r#""code":"Internal""#), "{}", e.reason);
        assert!(e.reason.contains(message), "{}", e.reason);
    }

    #[rstest]
    #[case::text(r#"{"input":"hi"}"#, "hi", json!({}))]
    #[case::context(r#"{"input":"hi","context":{"customer_id":"c1"}}"#, "hi", json!({ "customer_id": "c1" }))]
    fn run_inputs_parse(#[case] text: &str, #[case] input: &str, #[case] context: Value) {
        let r = parse_input(text).unwrap_or_else(|e| panic!("{}", e.reason));
        assert_eq!(r.input, input);
        assert_eq!(Value::Object(r.context), context);
    }

    #[rstest]
    #[case::not_json("{")]
    #[case::input_not_text(r#"{"input":{"q":1}}"#)]
    #[case::no_input(r#"{"context":{}}"#)]
    #[case::context_not_an_object(r#"{"input":"hi","context":[1]}"#)]
    fn bad_run_inputs_are_invalid_input(#[case] text: &str) {
        let Err(e) = parse_input(text) else { panic!("accepted {text}") };
        assert!(e.reason.contains(r#""code":"InvalidInput""#), "{}", e.reason);
    }
}
