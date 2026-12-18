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
    AdapterKind, Caps, ChatRequest, ChatResponse, Diagnostic, EventEnvelope, GatewayDecl, GatewayError, LoadErrors,
    Program, RunId, RunResult, StoreKind,
};
use agenz_ports::{CheckpointStore, Clock, Cx, Host, HumanChannel, LlmAdapter, SystemClock, TokenSink, async_trait};
use futures::Stream;
use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::host::{ChannelHost, CompositeHost, FnHost};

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

/// Callbacks the agent needs that the host does not provide.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct RegistrationError {
    pub agent: String,
    pub missing_tools: Vec<String>,
    pub missing_handlers: Vec<String>,
    pub missing_adapters: Vec<String>,
    /// People whose channel kind has no registered channel, as `name (kind)`, when
    /// nothing else answers them.
    pub missing_channels: Vec<String>,
    /// People the host answers for that the agent does not declare under `humans:`
    /// (and that are not `caller`): most likely a typo.
    pub unknown_humans: Vec<String>,
}

impl RegistrationError {
    pub fn is_empty(&self) -> bool {
        self.missing_tools.is_empty()
            && self.missing_handlers.is_empty()
            && self.missing_adapters.is_empty()
            && self.missing_channels.is_empty()
            && self.unknown_humans.is_empty()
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
        part("missing custom adapters", &self.missing_adapters)?;
        part("missing channels", &self.missing_channels)?;
        part("answers for people the agent does not declare under `humans:`", &self.unknown_humans)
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

    pub fn tool<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(Value, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.tool(name, f);
        self
    }

    pub fn handler<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(agenz_ports::StateView, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<agenz_model::StatePatch, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.handler(name, f);
        self
    }

    /// Answer `ask:<name>(...)` in code: `name` is a person declared under `humans:`, or
    /// `caller` for a plain `ask(...)`. Return an answer, or `HumanReply::Defer` to
    /// pause the run. Without it, an ask to someone with a channel goes through that
    /// channel, and any other ask pauses the run until `resume` brings the answer.
    pub fn ask<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(agenz_model::AskRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<agenz_ports::HumanReply, agenz_model::HostError>> + Send + 'static,
    {
        self.fns = self.fns.ask(name, f);
        self
    }

    /// Register a channel plugin: people declared with `humans.<name>.<kind>`, for its
    /// [`kind`](HumanChannel::kind), are asked through it. `http` is built in; registering
    /// another `http` replaces it.
    pub fn channel(mut self, channel: Arc<dyn HumanChannel>) -> Self {
        self.channels.insert(channel.kind().to_string(), channel);
        self
    }

    pub fn llm<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(ChatRequest, Cx) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ChatResponse, GatewayError>> + Send + 'static,
    {
        self.fns = self.fns.llm(name, f);
        self
    }

    /// Every ask goes to `host`, and nowhere else: no handler, no `http` channel (the
    /// test runner's mocked answers).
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
    pub fn fallback_humans(mut self, host: Arc<dyn Host>) -> Self {
        self.fallback = Some(host);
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

    /// Do not fail when tools, handlers, adapters or channels are missing, or when a
    /// channel would reject a person's config (they fail at call time instead). For
    /// tests, `agenz run --mocks`, and bindings probing a file before their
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
        let caps = |d: &GatewayDecl, m: &str| -> Option<Caps> { agenz_gateways::known_caps(d.adapter, m) };
        // `prompts:` is relative to the agent file (the working directory for a string).
        let prompts = crate::files::prompt_reader(match &self.source {
            Source::File(p) => crate::files::agent_dir(p),
            Source::Text { .. } => std::path::PathBuf::from("."),
        });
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

        // Hosts.
        let mut composite = CompositeHost::new();
        if !self.fns.is_empty() {
            composite = composite.layer(Arc::new(self.fns.clone()));
        }
        for h in &self.hosts {
            composite = composite.layer(h.clone());
        }
        // People the host's code answers for (`ask(name, ...)`).
        let mut answered: Vec<String> = self.fns.registry().humans;
        for h in &self.hosts {
            answered.extend(h.registry().humans);
        }
        answered.sort();
        answered.dedup();
        // People reached through a channel come after the host's own handlers.
        let (channels, missing_channels) = self.channels_for(&program, &answered)?;
        if !channels.is_empty() {
            composite = composite.layer(Arc::new(channels));
        }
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
            let mut reg = check_registration(&program, &composite);
            reg.missing_channels = missing_channels;
            reg.unknown_humans = answered
                .into_iter()
                .filter(|n| n != agenz_model::CALLER && !program.humans.contains_key(n))
                .collect();
            if !reg.is_empty() {
                return Err(AgentError::Registration(Box::new(reg)));
            }
        }

        // Adapters.
        let mut adapters: HashMap<String, Arc<dyn LlmAdapter>> = HashMap::new();
        for (name, decl) in &program.gateways {
            if decl.adapter == AdapterKind::Custom {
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
        let retention = program.checkpoints.as_ref().and_then(|c| c.retention);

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
                retention: retention.map(|d| d.duration()),
                poll: self.poll,
                origin,
            }),
        })
    }
}

impl AgentBuilder {
    /// The channel layer for the people who declare a channel, and the people whose
    /// channel kind nobody registered (as `name (kind)`). Those are only missing when
    /// nothing else answers them: no `ask(name, ...)` in code, no mocked answers, no
    /// fallback.
    fn channels_for(&self, p: &Program, answered: &[String]) -> Result<(ChannelHost, Vec<String>), AgentError> {
        let mut host = ChannelHost::new();
        let mut missing = vec![];
        let mut errors = vec![];
        let mut http: Option<Arc<dyn HumanChannel>> = None;
        for person in p.humans.values() {
            let Some(kind) = person.channel_kind() else { continue };
            let channel = match self.channels.get(kind) {
                Some(c) => Some(c.clone()),
                None if kind == "http" => {
                    if http.is_none() {
                        http = Some(Arc::new(agenz_tools::HttpHumans::new().map_err(AgentError::Config)?));
                    }
                    http.clone()
                }
                None => None,
            };
            match channel {
                // Without the registration check (a binding's probe, built before its
                // plugins are registered), configs are not checked either.
                Some(c) if !self.check_registration => host = host.person(person.clone(), c),
                Some(c) => match c.check(person) {
                    Ok(()) => host = host.person(person.clone(), c),
                    // Reported where the config is written.
                    Err(e) => {
                        let at = format!("humans.{}.{kind}", person.name);
                        errors.push(if e.starts_with(&at) { e } else { format!("{at}: {e}") });
                    }
                },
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
        Ok((host, missing))
    }
}

fn check_registration(p: &Program, host: &CompositeHost) -> RegistrationError {
    let r = host.registry();
    let req = &p.requirements;
    let mut e = RegistrationError { agent: p.name.clone(), ..Default::default() };
    e.missing_tools = req.tools.iter().filter(|t| !r.has_tool(t)).cloned().collect();
    e.missing_handlers = req.handlers.iter().filter(|t| !r.has_handler(t)).cloned().collect();
    e.missing_adapters = req.adapters.iter().filter(|t| !r.has_adapter(t)).cloned().collect();
    e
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
    retention: Option<Duration>,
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

    /// Run the agent with `input` (a JSON object of the declared inputs).
    pub async fn run(&self, input: Value) -> Result<RunResult, AgentError> {
        self.run_with(input, RunOptions::default()).await
    }

    pub async fn run_with(&self, input: Value, mut opts: RunOptions) -> Result<RunResult, AgentError> {
        let g = self.register(&mut opts);
        let r = self.inner.engine.start(input, opts).await.map_err(AgentError::from);
        g.finish(r)
    }

    /// Run and stream events. The last event is `run_ended`.
    pub fn stream(&self, input: Value) -> Result<RunStream, AgentError> {
        self.stream_with(input, RunOptions::default())
    }

    pub fn stream_with(&self, input: Value, opts: RunOptions) -> Result<RunStream, AgentError> {
        let input = self.inner.engine.validate_input(input)?;
        let this = self.clone();
        Ok(RunStream::spawn(opts, move |opts| async move { this.run_with(input, opts).await }))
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

    /// Delete finished runs older than `checkpoints.retention`. Returns how many.
    pub async fn purge_expired(&self) -> Result<u64, AgentError> {
        let Some(r) = self.inner.retention else { return Ok(0) };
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
