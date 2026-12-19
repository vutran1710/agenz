//! `AgentBuilder` and `Agent`: load an agent file, wire its ports, check registration,
//! and run it.

// `AgentError::Registration` carries every missing name; it is returned once, at build.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use agenz_engine::{Engine, EngineError, EngineOptions, EnvFn, RunOptions, StepMocks};
use agenz_loader::LoadOptions;
use agenz_model::{
    Caps, ChatRequest, ChatResponse, Diagnostic, EventEnvelope, GatewayDecl, GatewayError, GatewayKind, LoadErrors,
    Program, RunId, RunInput, RunResult, StoreKind, channel_kind,
};
use agenz_ports::{
    CheckpointStore, Clock, Cx, Host, HumanChannel, LlmAdapter, StateView, SystemClock, TokenSink, ToolSignature,
    async_trait,
};
use agenz_tools::{FileTools, FileToolsOptions};
use futures::Stream;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::host::{CompositeHost, FnHost};

/// Where checkpoints are stored.
#[derive(Clone, Default)]
pub enum Checkpoints {
    /// As configured by the agent's `checkpoints` block (default `memory`).
    #[default]
    Default,
    /// A store URI: `memory`, `sqlite:///abs/path.db`, `sqlite://rel/path.db`.
    Uri(String),
    /// A host-supplied store.
    Store(Arc<dyn CheckpointStore>),
}

impl fmt::Debug for Checkpoints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Checkpoints::Default => f.write_str("Default"),
            Checkpoints::Uri(u) => write!(f, "Uri({u})"),
            Checkpoints::Store(_) => f.write_str("Store(..)"),
        }
    }
}

/// What the agent needs that the app does not provide.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct RegistrationError {
    pub agent: String,
    /// Tools declared `{}` with no implementation.
    pub missing_tools: Vec<String>,
    /// `run:` handlers with no implementation.
    pub missing_handlers: Vec<String>,
    /// `type: custom` gateways with no implementation.
    pub missing_gateways: Vec<String>,
    /// People declared `{}` with no handler.
    pub missing_people: Vec<String>,
    /// People whose channel kind has no registered plugin, as `name (kind)`, when
    /// nothing else answers them.
    pub missing_channels: Vec<String>,
    /// People the app answers for that the agent does not have (its `ask:` block, or
    /// the implicit `user` when it has none): most likely a typo.
    pub unknown_people: Vec<String>,
}

impl RegistrationError {
    pub fn is_empty(&self) -> bool {
        self.missing_tools.is_empty()
            && self.missing_handlers.is_empty()
            && self.missing_gateways.is_empty()
            && self.missing_people.is_empty()
            && self.missing_channels.is_empty()
            && self.unknown_people.is_empty()
    }
}

impl fmt::Display for RegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "agent `{}` cannot run in this host:", self.agent)?;
        let mut part = |what: &str, v: &[String]| -> fmt::Result {
            if !v.is_empty() {
                write!(f, "\n  {what}: {}", v.join(", "))?;
            }
            Ok(())
        };
        part("missing tools", &self.missing_tools)?;
        part("missing handlers", &self.missing_handlers)?;
        part("missing custom gateways", &self.missing_gateways)?;
        part("people declared `{}` with no handler", &self.missing_people)?;
        part("missing channels", &self.missing_channels)?;
        part("handlers for people the agent's `ask:` block does not declare", &self.unknown_people)
    }
}

impl std::error::Error for RegistrationError {}

/// Errors creating or using an agent.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Load(LoadErrors),
    /// Boxed: it is much larger than the other variants (clippy `result_large_err`).
    #[error("{0}")]
    Registration(Box<RegistrationError>),
    #[error("{0}")]
    Config(String),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

impl From<RegistrationError> for AgentError {
    fn from(e: RegistrationError) -> Self {
        AgentError::Registration(Box::new(e))
    }
}

enum Source {
    File(PathBuf),
    Text { src: String, origin: Option<String> },
}

/// Builds an [`Agent`].
pub struct AgentBuilder {
    source: Source,
    checkpoints: Checkpoints,
    hosts: Vec<Arc<dyn Host>>,
    fns: FnHost,
    answer_all: Option<Arc<dyn Host>>,
    answer_first: Option<Arc<dyn Host>>,
    fallback: Option<Arc<dyn Host>>,
    channels: IndexMap<String, Arc<dyn HumanChannel>>,
    tools_options: FileToolsOptions,
    /// Whether tools declared with a runner run (false: they go to the hosts, mocked).
    file_tools: bool,
    env: Option<EnvFn>,
    mocks: Option<Arc<dyn StepMocks>>,
    adapters: HashMap<String, Arc<dyn LlmAdapter>>,
    clock: Option<Arc<dyn Clock>>,
    check_registration: bool,
    strict_env: bool,
    poll: Duration,
}

impl AgentBuilder {
    fn new(source: Source) -> Self {
        AgentBuilder {
            source,
            checkpoints: Checkpoints::Default,
            hosts: vec![],
            fns: FnHost::new(),
            answer_all: None,
            answer_first: None,
            fallback: None,
            channels: IndexMap::new(),
            tools_options: FileToolsOptions::default(),
            file_tools: true,
            env: None,
            mocks: None,
            adapters: HashMap::new(),
            clock: None,
            check_registration: true,
            strict_env: true,
            poll: Duration::from_millis(500),
        }
    }

    /// Load the agent from a file.
    pub fn from_file(path: impl AsRef<Path>) -> Self {
        Self::new(Source::File(path.as_ref().to_path_buf()))
    }

    /// Load the agent from YAML text. `origin` is shown in error reports.
    pub fn from_source(src: impl Into<String>, origin: Option<String>) -> Self {
        Self::new(Source::Text { src: src.into(), origin })
    }

    pub fn checkpoints(mut self, c: Checkpoints) -> Self {
        self.checkpoints = c;
        self
    }

    /// Add a host. Hosts added first win; closures registered with [`Self::tool`] etc.
    /// come before all of them.
    pub fn host(mut self, host: Arc<dyn Host>) -> Self {
        self.hosts.push(host);
        self
    }

    /// A tool the agent file declares `{}`: it gets the call's input and returns the
    /// tool's result.
    pub fn tool<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.tool(name, f);
        self
    }

    /// [`tool`](Self::tool) with a description and input schema for the model, used when
    /// the agent file gives none.
    pub fn tool_with<F, Fut>(mut self, signature: ToolSignature, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.tool_with(signature, f);
        self
    }

    /// A `run:` handler: it gets the step's `with:` value and a read-only view of the
    /// run, and returns the step's result.
    pub fn handler<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Value, StateView, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.handler(name, f);
        self
    }

    /// Answer the questions put to `name`, a person in the agent's `ask:` block (or
    /// `user` when it has none). Return an answer, or `HumanReply::Defer` to pause the
    /// run. A handler wins over the person's channel; without one, a question goes
    /// through the person's channel, and otherwise pauses the run until `resume` brings
    /// the answer.
    pub fn person<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(agenz_model::AskRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<agenz_ports::HumanReply, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.person(name, f);
        self
    }

    /// Register a channel plugin: people declared with `ask.<name>.<kind>`, for its
    /// [`kind`](HumanChannel::kind), are asked through it. `http` is built in; registering
    /// another `http` replaces it.
    pub fn channel(mut self, channel: Arc<dyn HumanChannel>) -> Self {
        self.channels.insert(channel.kind().to_string(), channel);
        self
    }

    /// The model behind a `type: custom` gateway.
    pub fn llm<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(ChatRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ChatResponse, GatewayError>> + Send + 'static,
    {
        self.fns = self.fns.llm(name, f);
        self
    }

    /// Every ask goes to `host`, and nowhere else: no handler, no channel (the test
    /// runner's mocked answers).
    pub fn answer_all(mut self, host: Arc<dyn Host>) -> Self {
        self.answer_all = Some(host);
        self
    }

    /// Every ask goes to `host` first; when it defers, the ask goes on as usual (the
    /// CLI's mocked answers).
    pub fn answer_first(mut self, host: Arc<dyn Host>) -> Self {
        self.answer_first = Some(host);
        self
    }

    /// Asks that nobody else answers go to `host` instead of pausing the run (the CLI's
    /// terminal prompt).
    pub fn fallback_people(mut self, host: Arc<dyn Host>) -> Self {
        self.fallback = Some(host);
        self
    }

    /// How the agent file's own tools run (`command`, `http`, `mcp`): whether commands
    /// may run, and their environment. Server mode refuses commands unless
    /// `allow_commands` is set.
    pub fn tools_options(mut self, opts: FileToolsOptions) -> Self {
        self.tools_options = opts;
        self
    }

    /// Never run the agent file's own tools: calls to tools declared with `command`,
    /// `http` or `mcp` go to the hosts like `{}` tools (the test runner's mocks).
    pub fn mock_file_tools(mut self) -> Self {
        self.file_tools = false;
        self
    }

    /// Environment for `$env.X` (default: the process environment).
    pub fn env(mut self, env: EnvFn) -> Self {
        self.env = Some(env);
        self
    }

    /// Environment from a fixed map only.
    pub fn env_map(self, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        let m: HashMap<String, String> = vars.into_iter().collect();
        self.env(Arc::new(move |k: &str| m.get(k).cloned()))
    }

    pub fn mocks(mut self, mocks: Arc<dyn StepMocks>) -> Self {
        self.mocks = Some(mocks);
        self
    }

    /// Use this adapter for a gateway instead of the built-in one.
    pub fn adapter(mut self, gateway: &str, adapter: Arc<dyn LlmAdapter>) -> Self {
        self.adapters.insert(gateway.to_string(), adapter);
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Do not fail when tools, handlers, gateways, people or channels are missing, or
    /// when a channel would reject a person's config (they fail at call time instead).
    /// For tests, `agenz run --mocks`, and bindings probing a file before their
    /// callbacks and plugins are registered.
    pub fn skip_registration_check(mut self) -> Self {
        self.check_registration = false;
        self
    }

    /// Resolve missing `$env.X` in config to nothing instead of failing the load.
    pub fn lenient_env(mut self) -> Self {
        self.strict_env = false;
        self
    }

    /// How often `wait` polls the store (default 500 ms).
    pub fn poll_interval(mut self, d: Duration) -> Self {
        self.poll = d;
        self
    }

    /// Load, wire and check the agent.
    pub fn build(self) -> Result<Agent, AgentError> {
        let (src, origin) = match &self.source {
            Source::File(p) => {
                let s = std::fs::read_to_string(p)
                    .map_err(|e| AgentError::Io(format!("cannot read {}: {e}", p.display())))?;
                (s, Some(p.display().to_string()))
            }
            Source::Text { src, origin } => (src.clone(), origin.clone()),
        };
        let env: EnvFn = self.env.clone().unwrap_or_else(|| Arc::new(|k: &str| std::env::var(k).ok()));
        let env_ref = |k: &str| env(k);
        let caps = |d: &GatewayDecl, m: &str| -> Option<Caps> { agenz_gateways::known_caps(d.kind, m) };
        // Relative paths (`prompts:`, tool programs) resolve against the agent file's
        // folder; for a string, the working directory.
        let folder = match &self.source {
            Source::File(p) => crate::files::agent_dir(p),
            Source::Text { .. } => PathBuf::from("."),
        };
        let prompts = crate::files::prompt_reader(folder.clone());
        let opts = LoadOptions {
            env: &env_ref,
            caps: Some(&caps),
            strict_env: self.strict_env,
            origin: origin.clone(),
            prompts: Some(&prompts),
        };
        let loaded = agenz_loader::load(&src, &opts).map_err(AgentError::Load)?;
        let program = Arc::new(loaded.program);
        let compiled = Arc::new(loaded.compiled);

        // Hosts: code first, then added hosts.
        let mut composite = CompositeHost::new();
        if !self.fns.is_empty() {
            composite = composite.layer(Arc::new(self.fns.clone()));
        }
        for h in &self.hosts {
            composite = composite.layer(h.clone());
        }
        // The agent file's own tools.
        let mut tools_options = self.tools_options.clone();
        if tools_options.env.is_none() {
            let env = env.clone();
            tools_options.env = Some(Arc::new(move |k: &str| env(k)));
        }
        if self.file_tools {
            let file_tools = FileTools::with_options(&program, &folder, tools_options).map_err(|e| {
                AgentError::Config(
                    e.0.iter().map(|c| format!("{}: {}", c.at, c.message)).collect::<Vec<_>>().join("; "),
                )
            })?;
            composite = composite.file_tools(&program, Arc::new(file_tools));
        }
        // People the app's code answers for.
        let mut answered: Vec<String> = self.fns.registry().people;
        for h in &self.hosts {
            answered.extend(h.registry().people);
        }
        answered.sort();
        answered.dedup();
        // Channels, for people nobody's code answers.
        let missing_channels = self.channels_for(&program, &answered, &mut composite)?;
        if let Some(h) = &self.answer_all {
            composite = composite.answer_all(h.clone());
        }
        if let Some(h) = &self.answer_first {
            composite = composite.answer_first(h.clone());
        }
        if let Some(h) = &self.fallback {
            composite = composite.fallback(h.clone());
        }
        if self.check_registration {
            let r = composite.registry();
            let req = &program.requirements;
            let answered_anyway = self.answer_all.is_some() || self.fallback.is_some();
            let reg = RegistrationError {
                agent: program.name.clone(),
                missing_tools: req.tools.iter().filter(|t| !r.has_tool(t)).cloned().collect(),
                missing_handlers: req.handlers.iter().filter(|t| !r.has_handler(t)).cloned().collect(),
                missing_gateways: req.adapters.iter().filter(|t| !r.has_adapter(t)).cloned().collect(),
                missing_people: if answered_anyway {
                    vec![]
                } else {
                    req.people.iter().filter(|p| !answered.contains(p)).cloned().collect()
                },
                missing_channels,
                // Without an `ask:` block the people are the implicit `user`.
                unknown_people: answered.into_iter().filter(|n| !program.people.contains_key(n)).collect(),
            };
            if !reg.is_empty() {
                return Err(AgentError::Registration(Box::new(reg)));
            }
        }

        // Model gateways.
        let mut adapters: HashMap<String, Arc<dyn LlmAdapter>> = HashMap::new();
        for (name, decl) in &program.gateways {
            if decl.kind == GatewayKind::Custom {
                continue;
            }
            let a = match self.adapters.get(name) {
                Some(a) => a.clone(),
                None => match agenz_gateways::build_adapter(decl) {
                    Ok(a) => a,
                    Err(e) => Arc::new(Unavailable { error: e }),
                },
            };
            adapters.insert(name.clone(), a);
        }
        for (name, a) in &self.adapters {
            adapters.entry(name.clone()).or_insert_with(|| a.clone());
        }

        // Store.
        let (store, persistent) = open_store(&program, &self.checkpoints)?;
        let keep = program.checkpoints.as_ref().and_then(|c| c.keep);

        let opts = EngineOptions {
            persist_every_step: persistent,
            mocks: self.mocks.clone(),
            env: env.clone(),
            clock: self.clock.clone().unwrap_or_else(|| Arc::new(SystemClock)),
            ..Default::default()
        };
        let engine = Engine::new(program, compiled, adapters, Arc::new(composite), store, opts);
        Ok(Agent {
            inner: Arc::new(AgentInner {
                engine,
                warnings: loaded.warnings,
                running: Mutex::new(HashMap::new()),
                keep: keep.map(|d| d.duration()),
                poll: self.poll,
                origin,
            }),
        })
    }
}

impl AgentBuilder {
    /// Add the channel for every person whose questions go through one (`http` or a
    /// plugin kind), checking each person's config; returns the people whose kind
    /// nobody registered (as `name (kind)`). Those are only missing when nothing else
    /// answers them: no handler in code, no mocked answers, no fallback.
    fn channels_for(
        &self,
        p: &Program,
        answered: &[String],
        composite: &mut CompositeHost,
    ) -> Result<Vec<String>, AgentError> {
        let mut missing = vec![];
        let mut errors = vec![];
        let mut used: IndexMap<String, Arc<dyn HumanChannel>> = IndexMap::new();
        for person in p.people.values() {
            let kind = person.channel.kind.as_str();
            if [channel_kind::APP, channel_kind::PAUSE, channel_kind::CLI].contains(&kind) {
                continue;
            }
            let channel =
                match self.channels.get(kind) {
                    Some(c) => Some(c.clone()),
                    None if kind == channel_kind::HTTP => match used.get(kind) {
                        Some(c) => Some(c.clone()),
                        None => Some(Arc::new(agenz_tools::HttpChannel::new().map_err(AgentError::Config)?)
                            as Arc<dyn HumanChannel>),
                    },
                    None => None,
                };
            match channel {
                Some(c) => {
                    // Without the registration check (a binding's probe, built before
                    // its plugins are registered), configs are not checked either.
                    if self.check_registration
                        && let Err(e) = c.check(person)
                    {
                        // Reported where the config is written.
                        let at = format!("ask.{}.{kind}", person.name);
                        errors.push(if e.starts_with(&at) { e } else { format!("{at}: {e}") });
                    }
                    used.entry(kind.to_string()).or_insert(c);
                }
                None => {
                    let answered_otherwise =
                        self.answer_all.is_some() || self.fallback.is_some() || answered.contains(&person.name);
                    if !answered_otherwise {
                        missing.push(format!("{} ({kind})", person.name));
                    }
                }
            }
        }
        if !errors.is_empty() {
            return Err(AgentError::Config(errors.join("; ")));
        }
        for c in used.into_values() {
            *composite = std::mem::take(composite).channel(c);
        }
        Ok(missing)
    }
}

fn open_store(p: &Program, c: &Checkpoints) -> Result<(Arc<dyn CheckpointStore>, bool), AgentError> {
    let uri = match c {
        Checkpoints::Store(s) => return Ok((s.clone(), true)),
        Checkpoints::Uri(u) => u.clone(),
        Checkpoints::Default => match &p.checkpoints {
            None => "memory".to_string(),
            Some(cfg) => match cfg.store {
                StoreKind::Memory => "memory".to_string(),
                StoreKind::Sqlite => match cfg.path.as_deref().map(str::trim) {
                    Some(path) if path.starts_with("sqlite:") => path.to_string(),
                    Some(path) if !path.is_empty() => format!("sqlite://{path}"),
                    // No path: `agenz.db` in the working directory, created if missing.
                    _ => "sqlite".to_string(),
                },
                StoreKind::Host => {
                    return Err(AgentError::Config(
                        "`checkpoints.store: host` needs a store from the host (checkpoints=...)".into(),
                    ));
                }
            },
        },
    };
    let persistent = !uri.trim().starts_with("memory");
    let store = agenz_stores::open_uri(&uri).map_err(|e| AgentError::Config(e.to_string()))?;
    Ok((store, persistent))
}

/// A gateway whose adapter could not be built (e.g. a missing API key): calls fail.
struct Unavailable {
    error: GatewayError,
}

#[async_trait]
impl LlmAdapter for Unavailable {
    fn kind(&self) -> &str {
        "unavailable"
    }
    fn caps(&self, _: &str) -> Option<Caps> {
        None
    }
    async fn chat(&self, _: ChatRequest, _: &Cx, _: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        Err(self.error.clone())
    }
}

struct AgentInner {
    engine: Engine,
    warnings: Vec<Diagnostic>,
    /// Runs executing in this process: their cancel token and, once the invocation
    /// returns, its result.
    running: Mutex<HashMap<RunId, InFlight>>,
    /// `checkpoints.keep`.
    keep: Option<Duration>,
    poll: Duration,
    origin: Option<String>,
}

/// A loaded, registered agent. Cheap to clone.
#[derive(Clone)]
pub struct Agent {
    inner: Arc<AgentInner>,
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent").field("name", &self.program().name).field("origin", &self.inner.origin).finish()
    }
}

/// Wait until `deadline` for an in-flight run's invocation to return. `Err` on
/// timeout; `Ok(None)` when it ended without a result (an error). The `watch::Ref`
/// guard is not `Send`, so it is cloned and dropped inside the inner future.
async fn finished(
    mut rx: watch::Receiver<Option<RunResult>>,
    deadline: tokio::time::Instant,
) -> Result<Option<RunResult>, tokio::time::error::Elapsed> {
    tokio::time::timeout_at(deadline, async move { rx.wait_for(Option::is_some).await.ok().and_then(|r| r.clone()) })
        .await
}

/// A run executing in this process: its cancel token and, once the invocation
/// returns, its result.
type InFlight = (CancellationToken, watch::Receiver<Option<RunResult>>);

/// Registers a run as in flight; publishes its result and removes it when dropped.
struct Running<'a> {
    agent: &'a AgentInner,
    run_id: RunId,
    done: watch::Sender<Option<RunResult>>,
    /// Whether this call registered the run. A second call for a run already executing
    /// here (a duplicate resume) neither replaces nor removes the first one's entry.
    owner: bool,
}

impl Running<'_> {
    fn finish(self, r: Result<RunResult, AgentError>) -> Result<RunResult, AgentError> {
        if let Ok(res) = &r {
            self.done.send_replace(Some(res.clone()));
        }
        r
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.owner
            && let Ok(mut m) = self.agent.running.lock()
        {
            m.remove(&self.run_id);
        }
    }
}

impl Agent {
    pub fn from_file(path: impl AsRef<Path>) -> AgentBuilder {
        AgentBuilder::from_file(path)
    }

    pub fn program(&self) -> &Arc<Program> {
        self.inner.engine.program()
    }

    /// The agent's flow as a Mermaid flowchart.
    pub fn graph(&self) -> String {
        agenz_loader::mermaid::graph(self.program())
    }

    pub fn engine(&self) -> &Engine {
        &self.inner.engine
    }

    /// Load warnings.
    pub fn warnings(&self) -> &[Diagnostic] {
        &self.inner.warnings
    }

    pub fn store(&self) -> &Arc<dyn CheckpointStore> {
        self.inner.engine.store()
    }

    fn register(&self, opts: &mut RunOptions) -> Running<'_> {
        let run_id = *opts.run_id.get_or_insert_with(RunId::new);
        let token = opts.cancel.clone().unwrap_or_default();
        opts.cancel = Some(token.clone());
        let (done, rx) = watch::channel(None);
        let owner = match self.inner.running.lock() {
            Ok(mut m) => match m.entry(run_id) {
                std::collections::hash_map::Entry::Occupied(_) => false,
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert((token, rx));
                    true
                }
            },
            Err(_) => false,
        };
        Running { agent: &self.inner, run_id, done, owner }
    }

    fn in_flight(&self, run_id: RunId) -> Option<InFlight> {
        self.inner.running.lock().ok().and_then(|m| m.get(&run_id).cloned())
    }

    /// Run the agent on `input`: text (`$input`), or a [`RunInput`] with `$context`.
    ///
    /// ```no_run
    /// # async fn demo(support: agenz::Agent) -> Result<(), agenz::AgentError> {
    /// use agenz::model::RunInput;
    /// let r = support.run("I was charged twice").await?;
    /// let ctx = serde_json::json!({"customer_id": "c1"}).as_object().cloned().unwrap();
    /// let r = support.run(RunInput::new("I was charged twice").with_context(ctx)).await?;
    /// # Ok(()) }
    /// ```
    pub async fn run(&self, input: impl Into<RunInput>) -> Result<RunResult, AgentError> {
        self.run_with(input, RunOptions::default()).await
    }

    pub async fn run_with(&self, input: impl Into<RunInput>, mut opts: RunOptions) -> Result<RunResult, AgentError> {
        let g = self.register(&mut opts);
        let r = self.inner.engine.start(input.into(), opts).await.map_err(AgentError::from);
        g.finish(r)
    }

    /// Run and stream events. The last event is `run_ended`.
    pub fn stream(&self, input: impl Into<RunInput>) -> RunStream {
        self.stream_with(input, RunOptions::default())
    }

    pub fn stream_with(&self, input: impl Into<RunInput>, opts: RunOptions) -> RunStream {
        let input = input.into();
        let this = self.clone();
        RunStream::spawn(opts, move |opts| async move { this.run_with(input, opts).await })
    }

    /// Answer pending asks and continue a paused run.
    pub async fn resume(&self, run_id: RunId, answers: Map<String, Value>) -> Result<RunResult, AgentError> {
        self.resume_with(run_id, answers, RunOptions::default()).await
    }

    pub async fn resume_with(
        &self,
        run_id: RunId,
        answers: Map<String, Value>,
        mut opts: RunOptions,
    ) -> Result<RunResult, AgentError> {
        opts.run_id = Some(run_id);
        let g = self.register(&mut opts);
        if !g.owner {
            // Executing in this process right now: it is not paused.
            return Err(EngineError::NotPaused { run_id, status: "running".into() }.into());
        }
        let r = self.inner.engine.resume(run_id, answers, opts).await.map_err(AgentError::from);
        g.finish(r)
    }

    pub fn stream_resume(&self, run_id: RunId, answers: Map<String, Value>) -> RunStream {
        self.stream_resume_with(run_id, answers, RunOptions::default())
    }

    /// [`Agent::stream_resume`] with options (cancel token, `allow_upgrade`, event sink).
    pub fn stream_resume_with(&self, run_id: RunId, answers: Map<String, Value>, mut opts: RunOptions) -> RunStream {
        opts.run_id = Some(run_id);
        let this = self.clone();
        RunStream::spawn(opts, move |opts| async move { this.resume_with(run_id, answers, opts).await })
    }

    /// Cancel a run. A run executing in this process stops at its next await point
    /// (its callbacks get up to 5 s to stop) and its final result is returned. A paused
    /// run is stopped in the store.
    pub async fn cancel(&self, run_id: RunId) -> Result<Option<RunResult>, AgentError> {
        if let Some((token, rx)) = self.in_flight(run_id) {
            token.cancel();
            let limit = self.inner.engine.options().abandon_after + Duration::from_secs(5);
            if let Ok(Some(r)) = finished(rx, tokio::time::Instant::now() + limit).await {
                return Ok(Some(r));
            }
            return self.get(run_id).await;
        }
        Ok(self.inner.engine.cancel(run_id).await?)
    }

    /// The latest stored result of a run; `None` when unknown or purged. A run in
    /// flight reads as its last checkpoint (`running`), or `None` before the first.
    pub async fn get(&self, run_id: RunId) -> Result<Option<RunResult>, AgentError> {
        Ok(self.inner.engine.get(run_id).await?)
    }

    /// Wait until the run reaches a terminal status or `timeout` passes, then return
    /// its latest result. Runs executing in this process are awaited directly, so a run
    /// that has not checkpointed yet is still waited for.
    pub async fn wait(&self, run_id: RunId, timeout: Duration) -> Result<Option<RunResult>, AgentError> {
        let until = tokio::time::Instant::now() + timeout;
        if let Some((_, rx)) = self.in_flight(run_id) {
            match finished(rx, until).await {
                Ok(Some(r)) if r.status.is_terminal() => return Ok(Some(r)),
                Ok(_) => {}
                Err(_) => return self.get(run_id).await,
            }
        }
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        Ok(self.inner.engine.wait(run_id, left, self.inner.poll).await?)
    }

    /// Delete finished runs older than `checkpoints.keep`. Returns how many.
    pub async fn purge_expired(&self) -> Result<u64, AgentError> {
        let Some(r) = self.inner.keep else { return Ok(0) };
        let now = SystemClock.now_ms();
        let before = now.saturating_sub(r.as_millis() as u64);
        self.store().purge(before).await.map_err(|e| AgentError::Engine(EngineError::Store(e)))
    }
}

/// Events of one run. Ends after `run_ended`; [`RunStream::result`] gives the result.
pub struct RunStream {
    run_id: RunId,
    rx: mpsc::UnboundedReceiver<EventEnvelope>,
    task: Option<JoinHandle<Result<RunResult, AgentError>>>,
    cancel: CancellationToken,
}

impl RunStream {
    fn spawn<F, Fut>(mut opts: RunOptions, f: F) -> RunStream
    where
        F: FnOnce(RunOptions) -> Fut,
        Fut: std::future::Future<Output = Result<RunResult, AgentError>> + Send + 'static,
    {
        let (tx, rx) = mpsc::unbounded_channel();
        let user = opts.events.take();
        opts.events = Some(Arc::new(move |e: EventEnvelope| {
            if let Some(u) = &user {
                u(e.clone());
            }
            let _ = tx.send(e);
        }));
        let run_id = *opts.run_id.get_or_insert_with(RunId::new);
        let cancel = opts.cancel.get_or_insert_with(CancellationToken::new).clone();
        let task = tokio::spawn(f(opts));
        RunStream { run_id, rx, task: Some(task), cancel }
    }

    pub fn run_id(&self) -> RunId {
        self.run_id
    }

    /// Cancel the run.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Drain the remaining events and return the run's result.
    pub async fn result(mut self) -> Result<RunResult, AgentError> {
        while self.rx.recv().await.is_some() {}
        match self.task.take() {
            Some(t) => t.await.map_err(|e| AgentError::Config(format!("run task failed: {e}")))?,
            None => Err(AgentError::Config("result already taken".into())),
        }
    }
}

impl Stream for RunStream {
    type Item = EventEnvelope;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<EventEnvelope>> {
        self.rx.poll_recv(cx)
    }
}
