//! Served agents: expand the config's globs, build every agent through the facade with
//! its own folder, the `provide:` block as a host and the shared checkpoint store, and
//! refuse agents that need something the server cannot supply.
//!
//! **Discovery.** Each `agents:` entry is a glob relative to the config file. A folder
//! it matches serves the folder's `agent.yaml`; a file it matches is served when it is
//! named `agent.yaml` or `*.agent.yaml` (other files, such as tests, mocks and the
//! server config itself, are skipped). An entry without wildcards names one agent file
//! (or folder) and is served whatever the file is called.
//!
//! **What must be there.** Built with the facade's registration check on. A served
//! agent fails to start, with every missing name listed, when a tool or `run:` handler
//! it declares `{}` is not in `provide:`, when it has a `type: custom` gateway (server
//! mode has no code to run one), or when someone in its `ask:` block uses a channel
//! plugin (`slack`, `email`, ...; `agenz serve` loads none). People declared `{}`
//! whom `provide.people` does not name pause the run, like `pause`; `cli` pauses too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agenz::model::{DiagCode, Program, StoreError, channel_kind};
use agenz::tools::{ConfigHost, FileToolsOptions};
use agenz::{Agent, AgentBuilder, AgentError, CheckpointStore, Checkpoints, Host, RegistrationError, RunId};
use indexmap::IndexMap;

use crate::config::{ServerConfig, StoreKind};
use crate::error::{AgentProblem, ServerError};

/// One served agent.
pub struct ServedAgent {
    pub name: String,
    pub path: PathBuf,
    pub agent: Agent,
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
        let provide: Arc<dyn Host> =
            Arc::new(ConfigHost::new(cfg.provide.clone()).map_err(|e| ServerError::Config(e.to_string()))?);
        let store = open_store(cfg)?;
        let (paths, mut problems) = discover(cfg);
        let mut agents: IndexMap<String, Arc<ServedAgent>> = IndexMap::new();
        for path in paths {
            let agent = match build_agent(&path, cfg, &store, &provide) {
                Ok(a) => a,
                Err(message) => {
                    problems.push(AgentProblem { path, message });
                    continue;
                }
            };
            let p = agent.program().clone();
            for w in agent.warnings() {
                // The server's shared store replaces the agent's own `checkpoints`.
                if w.code == DiagCode::PausableWithMemoryStore {
                    continue;
                }
                tracing::warn!(agent = %p.name, path = %path.display(), "{w}");
            }
            if cfg.checkpoints.store == StoreKind::Memory && p.can_pause() {
                tracing::warn!(
                    agent = %p.name,
                    "this agent can pause, but the server keeps runs in memory: paused runs are lost when it restarts (set `checkpoints: {{ store: sqlite }}`)"
                );
            }
            for person in paused_by_default(&p, cfg) {
                tracing::info!(agent = %p.name, person, "declared `{{}}` and not in `provide.people`: questions to them pause the run");
            }
            if let Some(prev) = agents.get(&p.name) {
                problems.push(AgentProblem {
                    path: path.clone(),
                    message: format!("agent name `{}` is already served from {}", p.name, prev.path.display()),
                });
                continue;
            }
            agents.insert(p.name.clone(), Arc::new(ServedAgent { name: p.name.clone(), path, agent }));
        }
        if !problems.is_empty() {
            return Err(ServerError::Agents(problems));
        }
        warn_unused_provide(cfg, &agents);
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

/// Whether a file name is an agent file: `agent.yaml` or `*.agent.yaml`.
pub fn is_agent_file(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "agent.yaml" || n.ends_with(".agent.yaml"))
}

fn has_wildcards(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

/// The agent files the config's globs name, in order, without duplicates, plus a
/// problem for each glob that is invalid or names no agent file.
fn discover(cfg: &ServerConfig) -> (Vec<PathBuf>, Vec<AgentProblem>) {
    let mut problems = vec![];
    let mut paths: Vec<PathBuf> = vec![];
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    for entry in &cfg.agents {
        let pattern = cfg.resolve_path(entry);
        let literal = !has_wildcards(entry);
        let matched = match glob::glob(&pattern.to_string_lossy()) {
            Ok(it) => it.filter_map(Result::ok).collect::<Vec<_>>(),
            Err(e) => {
                problems.push(AgentProblem { path: pattern, message: format!("invalid glob: {e}") });
                continue;
            }
        };
        let mut found = 0;
        for m in matched {
            let file = if m.is_dir() {
                m.join("agent.yaml")
            } else if literal || is_agent_file(&m) {
                m
            } else {
                continue;
            };
            if !file.is_file() || cfg.config_file.as_ref().is_some_and(|c| &canonical(&file) == c) {
                continue;
            }
            found += 1;
            if !paths.iter().any(|p| canonical(p) == canonical(&file)) {
                paths.push(file);
            }
        }
        if found == 0 {
            problems.push(AgentProblem {
                path: pattern,
                message: "matched no agent files (a folder's `agent.yaml`, or `*.agent.yaml`)".into(),
            });
        }
    }
    (paths, problems)
}

fn builder(path: &Path, cfg: &ServerConfig, store: &Arc<dyn CheckpointStore>, provide: &Arc<dyn Host>) -> AgentBuilder {
    Agent::from_file(path)
        .checkpoints(Checkpoints::Store(store.clone()))
        .host(provide.clone())
        .tools_options(FileToolsOptions { allow_commands: cfg.allow_commands, env: None })
}

/// Build one agent, or say in plain words why the server cannot serve it.
fn build_agent(
    path: &Path,
    cfg: &ServerConfig,
    store: &Arc<dyn CheckpointStore>,
    provide: &Arc<dyn Host>,
) -> Result<Agent, String> {
    let agent = match builder(path, cfg, store, provide).build() {
        Ok(a) => a,
        Err(AgentError::Registration(reg)) => {
            let problems = missing(&reg);
            if !problems.is_empty() {
                return Err(cannot_serve(&reg.agent, &problems));
            }
            // What is left is what server mode tolerates: people declared `{}` that
            // `provide:` does not name (they pause), and people `provide:` answers for
            // that this agent does not declare (`provide:` is shared by every agent).
            // The channels were checked by the first build.
            builder(path, cfg, store, provide).skip_registration_check().build().map_err(|e| e.to_string())?
        }
        Err(e) => return Err(e.to_string()),
    };
    let p = agent.program();
    let plugins = plugin_people(p);
    if !plugins.is_empty() {
        return Err(cannot_serve(&p.name, &[plugins_line(&plugins)]));
    }
    Ok(agent)
}

/// What a registration error lists that the server cannot supply, one line each.
fn missing(reg: &RegistrationError) -> Vec<String> {
    let mut out = vec![];
    if !reg.missing_tools.is_empty() {
        out.push(format!(
            "tools declared `{{}}` that `provide.tools` does not provide: {}",
            reg.missing_tools.join(", ")
        ));
    }
    if !reg.missing_handlers.is_empty() {
        out.push(format!(
            "`run:` handlers that `provide.handlers` does not provide: {}",
            reg.missing_handlers.join(", ")
        ));
    }
    if !reg.missing_gateways.is_empty() {
        out.push(format!(
            "`type: custom` gateways, which need code and are not available in server mode: {}",
            reg.missing_gateways.join(", ")
        ));
    }
    if !reg.missing_channels.is_empty() {
        out.push(plugins_line(&reg.missing_channels));
    }
    out
}

fn plugins_line(people: &[String]) -> String {
    format!(
        "people on channel plugins, which `agenz serve` does not load (declare them `pause` or `http`, or embed the agent in an app that registers the plugin): {}",
        people.join(", ")
    )
}

fn cannot_serve(agent: &str, problems: &[String]) -> String {
    let mut s = format!("agent `{agent}` cannot be served:");
    for p in problems {
        s.push_str("\n- ");
        s.push_str(p);
    }
    s
}

/// People whose channel is a plugin kind, as `name (kind)`.
fn plugin_people(p: &Program) -> Vec<String> {
    let built_in = [channel_kind::APP, channel_kind::PAUSE, channel_kind::CLI, channel_kind::HTTP];
    p.people
        .values()
        .filter(|x| !built_in.contains(&x.channel.kind.as_str()))
        .map(|x| format!("{} ({})", x.name, x.channel.kind))
        .collect()
}

/// People declared `{}` that `provide.people` does not name.
fn paused_by_default<'a>(p: &'a Program, cfg: &ServerConfig) -> Vec<&'a str> {
    p.requirements.people.iter().filter(|n| !cfg.provide.people.contains_key(*n)).map(String::as_str).collect()
}

/// Warn about `provide:` entries no served agent uses (most likely a typo).
fn warn_unused_provide(cfg: &ServerConfig, agents: &IndexMap<String, Arc<ServedAgent>>) {
    let mut tools: HashSet<&str> = HashSet::new();
    let mut handlers: HashSet<&str> = HashSet::new();
    let mut people: HashSet<&str> = HashSet::new();
    for a in agents.values() {
        let p = a.program();
        tools.extend(p.requirements.tools.iter().map(String::as_str));
        handlers.extend(p.requirements.handlers.iter().map(String::as_str));
        people.extend(p.people.keys().map(String::as_str));
    }
    let sections: [(&str, Vec<&String>, &HashSet<&str>, &str); 3] = [
        ("tools", cfg.provide.tools.keys().collect(), &tools, "declares this tool `{}`"),
        ("handlers", cfg.provide.handlers.keys().collect(), &handlers, "runs this handler"),
        ("people", cfg.provide.people.keys().collect(), &people, "may ask this person"),
    ];
    for (section, names, used, what) in sections {
        for n in names.into_iter().filter(|n| !used.contains(n.as_str())) {
            tracing::warn!("provide.{section}.{n}: no served agent {what}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::folder_file("agents/support/agent.yaml", true)]
    #[case::named("support.agent.yaml", true)]
    #[case::plain_yaml("support.yaml", false)]
    #[case::test_file("escalates.test.yaml", false)]
    #[case::server_config("server.agenz.yaml", false)]
    #[case::agent_yml("agent.yml", false)]
    fn agent_file_names(#[case] path: &str, #[case] want: bool) {
        assert_eq!(is_agent_file(Path::new(path)), want);
    }

    #[rstest]
    #[case::star("agents/*.agent.yaml", true)]
    #[case::question("a?.agent.yaml", true)]
    #[case::class("[ab].agent.yaml", true)]
    #[case::literal("agents/support.yaml", false)]
    fn wildcards(#[case] pattern: &str, #[case] want: bool) {
        assert_eq!(has_wildcards(pattern), want);
    }
}
