//! Served agents: expand the config's globs, build every agent through the facade with
//! the config host and the shared checkpoint store, and precompute what the protocols
//! serve about each one (schemas, the input free text maps to).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agenz::model::schema::{SchemaMode, schema_for};
use agenz::model::{DiagCode, Program, StoreError, Ty};
use agenz::tools::ConfigHost;
use agenz::{Agent, AgentBuilder, CheckpointStore, Checkpoints, Host, RunId};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::config::{ServerConfig, StoreKind};
use crate::error::{AgentProblem, ServerError};

/// One served agent.
pub struct ServedAgent {
    pub name: String,
    pub path: PathBuf,
    pub agent: Agent,
    /// JSON Schema of the run input (the declared `inputs`).
    pub input_schema: Value,
    /// JSON Schema of `RunResult.output`.
    pub output_schema: Value,
    /// Ask id -> `{ step, to, select, custom, schema }` (the static answer schema).
    pub answer_schemas: Value,
    /// The input that free text (an AG-UI user message, an A2A text part) fills: an
    /// input named `message` of type string, or the only input when it is a string.
    pub text_input: Option<String>,
}

impl ServedAgent {
    pub fn program(&self) -> &Arc<Program> {
        self.agent.program()
    }
}

/// Every served agent, by name, and the store they share.
pub struct Registry {
    agents: IndexMap<String, Arc<ServedAgent>>,
    store: Arc<dyn CheckpointStore>,
}

impl Registry {
    /// Load every agent of the config. Problems across all agents are reported together.
    pub fn load(cfg: &ServerConfig) -> Result<Registry, ServerError> {
        let store = open_store(cfg)?;
        let host: Arc<dyn Host> = Arc::new(ConfigHost::new(cfg.tools_config()).map_err(ServerError::Config)?);
        let mut problems: Vec<AgentProblem> = Vec::new();
        let mut paths: Vec<PathBuf> = Vec::new();
        for src in &cfg.agents {
            let pattern = cfg.resolve_path(&src.path);
            let pat = pattern.to_string_lossy().to_string();
            let matched = match glob::glob(&pat) {
                Ok(it) => it
                    .filter_map(Result::ok)
                    .filter(|p| p.is_file())
                    .filter(|p| {
                        cfg.config_file.as_ref().is_none_or(|c| std::fs::canonicalize(p).ok().as_ref() != Some(c))
                    })
                    .collect::<Vec<_>>(),
                Err(e) => {
                    problems.push(AgentProblem { path: pattern.clone(), message: format!("invalid glob: {e}") });
                    continue;
                }
            };
            if matched.is_empty() {
                problems.push(AgentProblem { path: pattern.clone(), message: "matched no agent files".into() });
            }
            for p in matched {
                if !paths.contains(&p) {
                    paths.push(p);
                }
            }
        }

        let mut agents: IndexMap<String, Arc<ServedAgent>> = IndexMap::new();
        for path in paths {
            // Asks to people with an `http` channel are posted there; every other ask
            // pauses the run until the answer comes through `resume`.
            let b = AgentBuilder::from_file(&path).checkpoints(Checkpoints::Store(store.clone())).host(host.clone());
            match b.build() {
                Ok(agent) => {
                    for w in agent.warnings() {
                        // The server's shared store replaces the agent's own `checkpoints`.
                        if w.code == DiagCode::PausableWithMemoryStore {
                            continue;
                        }
                        tracing::warn!(agent = %agent.program().name, path = %path.display(), "{w}");
                    }
                    if cfg.checkpoints.store == StoreKind::Memory && agent.program().can_pause() {
                        tracing::warn!(
                            agent = %agent.program().name,
                            "this agent can pause, but the server keeps runs in memory: paused runs are lost when it restarts (set `checkpoints: {{ store: sqlite }}`)"
                        );
                    }
                    let name = agent.program().name.clone();
                    if let Some(prev) = agents.get(&name) {
                        problems.push(AgentProblem {
                            path: path.clone(),
                            message: format!("agent name `{name}` is already served from {}", prev.path.display()),
                        });
                        continue;
                    }
                    agents.insert(name, Arc::new(served(agent, path)));
                }
                Err(e) => problems.push(AgentProblem { path, message: e.to_string() }),
            }
        }
        if !problems.is_empty() {
            return Err(ServerError::Agents(problems));
        }
        Ok(Registry { agents, store })
    }

    pub fn get(&self, name: &str) -> Option<&Arc<ServedAgent>> {
        self.agents.get(name)
    }

    pub fn names(&self) -> Vec<String> {
        self.agents.keys().cloned().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<ServedAgent>> {
        self.agents.values()
    }

    pub fn store(&self) -> &Arc<dyn CheckpointStore> {
        &self.store
    }

    /// The served agent a stored run belongs to.
    pub async fn agent_of_run(&self, run_id: RunId) -> Result<Option<Arc<ServedAgent>>, StoreError> {
        Ok(self.store.load(run_id).await?.and_then(|cp| self.agents.get(&cp.agent.name).cloned()))
    }
}

fn open_store(cfg: &ServerConfig) -> Result<Arc<dyn CheckpointStore>, ServerError> {
    let uri = match cfg.checkpoints.store {
        StoreKind::Memory => "memory".to_string(),
        StoreKind::Sqlite => {
            // No path: `agenz.db` next to the config file, created if missing.
            let p = cfg.checkpoints.path.as_deref().map(str::trim).filter(|p| !p.is_empty());
            let p = p.unwrap_or(agenz::stores::DEFAULT_SQLITE_FILE);
            if p.starts_with("sqlite:") {
                p.to_string()
            } else {
                let abs = absolute(&cfg.resolve_path(p));
                if let Some(dir) = abs.parent()
                    && !dir.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(dir)
                        .map_err(|e| ServerError::Store(format!("cannot create {}: {e}", dir.display())))?;
                }
                format!("sqlite://{}", abs.display())
            }
        }
    };
    agenz::stores::open_uri(&uri).map_err(|e| ServerError::Store(e.to_string()))
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
}

fn served(agent: Agent, path: PathBuf) -> ServedAgent {
    let p = agent.program().clone();
    let input_schema = schema_for(&p.types, &Ty::record(p.inputs.clone()), SchemaMode::Standard);
    let output_schema = schema_for(&p.types, &Ty::record(p.output_types()), SchemaMode::Standard);
    let mut answers = Map::new();
    for (id, decl) in &p.asks {
        answers.insert(
            id.to_string(),
            json!({
                "step": decl.step,
                "to": decl.to,
                "select": decl.select,
                "custom": decl.custom,
                "schema": schema_for(&p.types, &decl.answer_ty, SchemaMode::Standard),
            }),
        );
    }
    ServedAgent {
        name: p.name.clone(),
        path,
        agent,
        input_schema,
        output_schema,
        answer_schemas: Value::Object(answers),
        text_input: text_input(&p),
    }
}

fn is_string(t: &Ty) -> bool {
    match t {
        Ty::String => true,
        Ty::Optional(inner) => matches!(**inner, Ty::String),
        _ => false,
    }
}

fn text_input(p: &Program) -> Option<String> {
    if p.inputs.get("message").is_some_and(is_string) {
        return Some("message".into());
    }
    match p.inputs.iter().collect::<Vec<_>>().as_slice() {
        [(name, t)] if is_string(t) => Some((*name).clone()),
        _ => None,
    }
}
