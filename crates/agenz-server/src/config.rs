//! The server config (`server.agenz.yaml`).
//!
//! ```yaml
//! listen: 0.0.0.0:8080
//! agents: [./agents/*/agent.yaml, ./more/*.agent.yaml]   # globs, relative to this file
//! checkpoints: { store: sqlite, path: ./runs.db, keep: 7d }
//! auth:
//!   api_keys: $env.AGENZ_API_KEYS       # comma-separated, or a list (below)
//!   jwt: { issuer: "https://auth.example.com", audience: agenz }
//! context_from_token: [sub, email]        # JWT claims passed as $context
//! limits: { max_concurrent_runs: 256, per_agent_concurrent_runs: 64, max_queued_runs: 1024 }
//! protocols: { rest: true, agui: true, a2a: true }
//! allow_commands: false                   # `command:` tools refused unless true
//! provide:                                # tools, handlers and people declared `{}`
//!   tools: { send_email: { http: { url: https://mail.internal/send } } }
//!   handlers: { log_conversation: { http: { url: https://crm.internal/log } } }
//!   people: { customer: pause }
//! shutdown_grace: 30s
//! ```
//!
//! A string value that is exactly `$env.NAME`, optionally followed by `?? "default"`, is
//! replaced by the environment variable when the config is loaded. A reference to an
//! unset variable without a default is an error. Numbers and booleans may come from the
//! environment as strings.

use std::path::{Path, PathBuf};

use agenz::model::Dur;
use agenz::tools::ProvideConfig;
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_json::Value;

use crate::error::ServerError;

/// The whole server config, `$env`-resolved.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Address to listen on (default `0.0.0.0:8080`).
    #[serde(default = "default_listen")]
    pub listen: String,
    /// Globs of the agents to serve, relative to this file: a folder's `agent.yaml`
    /// or `*.agent.yaml` files. Each agent is served under its `name`.
    #[serde(deserialize_with = "one_or_many_strings")]
    pub agents: Vec<String>,
    /// One checkpoint store shared by every served agent (default `memory`).
    #[serde(default)]
    pub checkpoints: CheckpointsConfig,
    /// API keys and/or JWT. Without an `auth` block every route is open (a warning is
    /// logged at startup).
    #[serde(default)]
    pub auth: Option<AuthConfig>,
    /// JWT claims passed to runs as `$context.<claim>`. For a request authenticated
    /// with a JWT they replace whatever the request's `context` says for those keys.
    #[serde(default, deserialize_with = "one_or_many_strings")]
    pub context_from_token: Vec<String>,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub protocols: ProtocolsConfig,
    /// Whether tools with `command:` (and MCP servers started with `command`) may run
    /// (default `false`: an agent that has one refuses to start).
    #[serde(default, deserialize_with = "lenient_bool")]
    pub allow_commands: bool,
    /// What an embedding app would provide: the tools, `run:` handlers and people the
    /// agents declare as `{}`, as HTTP endpoints or MCP tools (`agenz::tools`).
    #[serde(default)]
    pub provide: ProvideConfig,
    /// How long running runs may continue after SIGTERM before they are cancelled.
    #[serde(default = "default_grace")]
    pub shutdown_grace: Dur,
    /// External base URL (e.g. `https://agents.example.com`) used in A2A Agent Cards.
    /// Default: derived from each request's `Host` / `X-Forwarded-*` headers.
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub events: EventsConfig,
    /// How often expired checkpoints are purged (default `1h`).
    #[serde(default = "default_purge_interval")]
    pub purge_interval: Dur,
    /// Directory relative paths are resolved against (the config file's directory).
    #[serde(skip)]
    pub base_dir: PathBuf,
    /// The config file itself, when loaded from a file: agent globs never match it.
    #[serde(skip)]
    pub config_file: Option<PathBuf>,
}

/// Where checkpoints are stored: `memory` or `sqlite` (the short form), or
/// `{ store, path, keep }`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheckpointsConfig {
    pub store: StoreKind,
    /// The sqlite file, relative to the config file; `agenz.db` next to it when unset.
    pub path: Option<String>,
    /// Delete finished runs older than this. When unset, each agent's own
    /// `checkpoints.keep` applies.
    pub keep: Option<Dur>,
}

impl<'de> Deserialize<'de> for CheckpointsConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Long {
            #[serde(default)]
            store: StoreKind,
            #[serde(default)]
            path: Option<String>,
            #[serde(default)]
            keep: Option<Dur>,
        }
        match Value::deserialize(d)? {
            v @ Value::String(_) => {
                let store = StoreKind::deserialize(v).map_err(de::Error::custom)?;
                Ok(CheckpointsConfig { store, path: None, keep: None })
            }
            v @ Value::Object(_) => {
                let l = Long::deserialize(v).map_err(de::Error::custom)?;
                Ok(CheckpointsConfig { store: l.store, path: l.path, keep: l.keep })
            }
            _ => Err(de::Error::custom("checkpoints is `memory`, `sqlite`, or `{ store, path, keep }`")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    #[default]
    Memory,
    Sqlite,
}

/// Authentication. Every route except `/healthz` and `/readyz` requires a credential.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// A comma-separated string of keys, or a list of keys and `{ key, agents }` entries.
    #[serde(default)]
    pub api_keys: ApiKeys,
    #[serde(default)]
    pub jwt: Option<JwtConfig>,
    /// Serve A2A Agent Cards without a credential (default `false`).
    #[serde(default, deserialize_with = "lenient_bool")]
    pub public_agent_cards: bool,
}

/// Configured API keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiKeys {
    /// Present when the config has an `api_keys` entry (even if it resolved to nothing).
    pub configured: bool,
    pub keys: Vec<ApiKey>,
}

/// One API key, optionally limited to some agents.
#[derive(Clone, PartialEq)]
pub struct ApiKey {
    pub key: String,
    /// `None`: every agent.
    pub agents: Option<Vec<String>>,
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKey").field("key", &"<redacted>").field("agents", &self.agents).finish()
    }
}

impl<'de> Deserialize<'de> for ApiKeys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Scoped {
            key: String,
            #[serde(default)]
            agents: Option<Vec<String>>,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Item {
            Key(String),
            Scoped(Scoped),
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Csv(String),
            List(Vec<Item>),
        }
        let split = |s: &str| -> Vec<ApiKey> {
            s.split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(|k| ApiKey { key: k.to_string(), agents: None })
                .collect()
        };
        let raw = Raw::deserialize(d).map_err(|_| {
            de::Error::custom("api_keys is a comma-separated string or a list of keys and { key, agents } entries")
        })?;
        let keys = match raw {
            Raw::Csv(s) => split(&s),
            Raw::List(items) => items
                .into_iter()
                .flat_map(|it| match it {
                    Item::Key(s) => split(&s),
                    Item::Scoped(s) if s.key.trim().is_empty() => vec![],
                    Item::Scoped(s) => vec![ApiKey { key: s.key.trim().to_string(), agents: s.agents }],
                })
                .collect(),
        };
        Ok(ApiKeys { configured: true, keys })
    }
}

/// JWT bearer tokens verified against the issuer's JWKS.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtConfig {
    /// Expected `iss`. Also the OIDC discovery base when `jwks_url` is unset.
    pub issuer: String,
    /// Expected `aud` (one or several).
    pub audience: OneOrMany,
    /// JWKS URL. Default: `jwks_uri` from `{issuer}/.well-known/openid-configuration`.
    #[serde(default)]
    pub jwks_url: Option<String>,
    /// Accepted algorithms (default: RS256/384/512, PS256/384/512, ES256/384, EdDSA).
    #[serde(default)]
    pub algorithms: Vec<String>,
    /// A claim listing the agents the token may use (array or space-separated string).
    /// When unset, or the claim is absent, the token may use every agent.
    #[serde(default)]
    pub agents_claim: Option<String>,
    /// Clock skew allowed on `exp`/`nbf` (default `60s`).
    #[serde(default = "default_leeway")]
    pub leeway: Dur,
    /// How long fetched keys are cached (default `10m`).
    #[serde(default = "default_jwks_ttl")]
    pub jwks_cache: Dur,
}

/// A string or a list of strings.
#[derive(Clone, Debug, PartialEq)]
pub struct OneOrMany(pub Vec<String>);

impl<'de> Deserialize<'de> for OneOrMany {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        one_or_many_strings(d).map(OneOrMany)
    }
}

fn one_or_many_strings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Raw::deserialize(d).map_err(|_| de::Error::custom("expected a string or a list of strings"))? {
        Raw::One(s) => vec![s],
        Raw::Many(v) => v,
    })
}

/// Admission control and request limits.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    /// Run invocations executing at once, server-wide.
    #[serde(default = "d_256", deserialize_with = "lenient_usize")]
    pub max_concurrent_runs: usize,
    /// Run invocations executing at once, per agent.
    #[serde(default = "d_64", deserialize_with = "lenient_usize")]
    pub per_agent_concurrent_runs: usize,
    /// Invocations waiting for a slot; beyond this new runs get `429`.
    #[serde(default = "d_1024", deserialize_with = "lenient_usize")]
    pub max_queued_runs: usize,
    /// Request body cap in bytes (default 1 MiB).
    #[serde(default = "d_body", deserialize_with = "lenient_usize")]
    pub max_body_bytes: usize,
    /// `Retry-After` sent with `429` and `503` (default `1s`).
    #[serde(default = "default_retry_after")]
    pub retry_after: Dur,
    /// Upper bound for `GET /v1/runs/{id}?wait=` (default `5m`).
    #[serde(default = "default_max_wait")]
    pub max_wait: Dur,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        LimitsConfig {
            max_concurrent_runs: d_256(),
            per_agent_concurrent_runs: d_64(),
            max_queued_runs: d_1024(),
            max_body_bytes: d_body(),
            retry_after: default_retry_after(),
            max_wait: default_max_wait(),
        }
    }
}

/// Which route groups are served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolsConfig {
    #[serde(default = "yes", deserialize_with = "lenient_bool")]
    pub rest: bool,
    #[serde(default = "yes", deserialize_with = "lenient_bool")]
    pub agui: bool,
    #[serde(default = "yes", deserialize_with = "lenient_bool")]
    pub a2a: bool,
}

impl Default for ProtocolsConfig {
    fn default() -> Self {
        ProtocolsConfig { rest: true, agui: true, a2a: true }
    }
}

/// Per-run event buffers (for SSE replay with `Last-Event-ID`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsConfig {
    /// How long a run's events are kept after it ends (default `10m`).
    #[serde(default = "default_events_retention")]
    pub retention: Dur,
    /// How long the events of a paused run are kept after it paused (default `24h`).
    #[serde(default = "default_paused_retention")]
    pub paused_retention: Dur,
    /// Ring-buffer size per run; older events are dropped (default 10000).
    #[serde(default = "d_events", deserialize_with = "lenient_usize")]
    pub max_per_run: usize,
}

impl Default for EventsConfig {
    fn default() -> Self {
        EventsConfig {
            retention: default_events_retention(),
            paused_retention: default_paused_retention(),
            max_per_run: d_events(),
        }
    }
}

fn default_listen() -> String {
    "0.0.0.0:8080".into()
}
fn default_grace() -> Dur {
    Dur::from_secs(30)
}
fn default_purge_interval() -> Dur {
    Dur::from_secs(3600)
}
fn default_leeway() -> Dur {
    Dur::from_secs(60)
}
fn default_jwks_ttl() -> Dur {
    Dur::from_secs(600)
}
fn default_retry_after() -> Dur {
    Dur::from_secs(1)
}
fn default_max_wait() -> Dur {
    Dur::from_secs(300)
}
fn default_events_retention() -> Dur {
    Dur::from_secs(600)
}
fn default_paused_retention() -> Dur {
    Dur::from_secs(86_400)
}
fn d_256() -> usize {
    256
}
fn d_64() -> usize {
    64
}
fn d_1024() -> usize {
    1024
}
fn d_body() -> usize {
    1024 * 1024
}
fn d_events() -> usize {
    10_000
}
fn yes() -> bool {
    true
}

/// A non-negative integer, also from a string (values that came from `$env`).
fn lenient_usize<'de, D: Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    match Value::deserialize(d)? {
        Value::Number(n) => n
            .as_u64()
            .map(|n| n as usize)
            .ok_or_else(|| de::Error::custom(format!("expected a non-negative integer, found {n}"))),
        Value::String(s) => {
            s.trim().parse().map_err(|_| de::Error::custom(format!("expected a non-negative integer, found `{s}`")))
        }
        other => Err(de::Error::custom(format!("expected a non-negative integer, found {other}"))),
    }
}

/// A boolean, also from a string (values that came from `$env`).
fn lenient_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    match Value::deserialize(d)? {
        Value::Bool(b) => Ok(b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(true),
            "false" | "no" | "off" | "0" | "" => Ok(false),
            _ => Err(de::Error::custom(format!("expected a boolean, found `{s}`"))),
        },
        other => Err(de::Error::custom(format!("expected a boolean, found {other}"))),
    }
}

/// Top-level keys of earlier configs, with where their content goes now.
const MOVED: &[(&str, &str)] = &[
    ("tools", "tools the agents declare `{}` go under `provide.tools`"),
    ("handlers", "`run:` handlers go under `provide.handlers`"),
    ("hooks", "people the agents declare `{}` go under `provide.people` (`pause` or `{ http: ... }`)"),
    ("human_hook", "people the agents declare `{}` go under `provide.people` (`pause` or `{ http: ... }`)"),
];

impl ServerConfig {
    /// Read and resolve a config file, with `$env` from the process environment.
    pub fn from_file(path: &Path) -> Result<ServerConfig, ServerError> {
        let src = std::fs::read_to_string(path)
            .map_err(|e| ServerError::Io(format!("cannot read {}: {e}", path.display())))?;
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let base = if base.as_os_str().is_empty() { PathBuf::from(".") } else { base };
        let mut cfg = Self::from_yaml(&src, &base, &|k| std::env::var(k).ok()).map_err(|e| match e {
            ServerError::Config(m) => ServerError::Config(format!("{}: {m}", path.display())),
            other => other,
        })?;
        cfg.config_file = Some(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
        Ok(cfg)
    }

    /// Parse config text. Relative paths resolve against `base_dir`; `$env.X` against `env`.
    pub fn from_yaml(
        src: &str,
        base_dir: &Path,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<ServerConfig, ServerError> {
        let mut v = agenz::testing::yaml_value(src).map_err(ServerError::Config)?;
        if v.is_null() {
            return Err(ServerError::Config("the config is empty".into()));
        }
        let mut errors = Vec::new();
        for (key, now) in MOVED {
            if v.get(key).is_some() {
                errors.push(format!("`{key}` is not a server config key: {now}"));
            }
        }
        resolve_env(&mut v, "", env, &mut errors);
        if !errors.is_empty() {
            return Err(ServerError::Config(errors.join("; ")));
        }
        let mut cfg: ServerConfig = serde_json::from_value(v).map_err(|e| ServerError::Config(e.to_string()))?;
        cfg.base_dir = base_dir.to_path_buf();
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), ServerError> {
        let mut errors: Vec<String> = Vec::new();
        if self.agents.is_empty() {
            errors.push("`agents` lists no agent files".into());
        }
        for (i, a) in self.agents.iter().enumerate() {
            if a.trim().is_empty() {
                errors.push(format!("agents[{i}] is empty"));
            }
        }
        for (i, c) in self.context_from_token.iter().enumerate() {
            if c.trim().is_empty() {
                errors.push(format!("context_from_token[{i}] is empty"));
            }
        }
        if self.listen.trim().is_empty() {
            errors.push("`listen` is empty".into());
        }
        let l = &self.limits;
        if l.max_concurrent_runs == 0 {
            errors.push("limits.max_concurrent_runs must be at least 1".into());
        }
        if l.per_agent_concurrent_runs == 0 {
            errors.push("limits.per_agent_concurrent_runs must be at least 1".into());
        }
        if l.max_body_bytes == 0 {
            errors.push("limits.max_body_bytes must be at least 1".into());
        }
        if self.events.max_per_run == 0 {
            errors.push("events.max_per_run must be at least 1".into());
        }
        if !self.protocols.rest && !self.protocols.agui && !self.protocols.a2a {
            errors.push("`protocols` disables every protocol".into());
        }
        if let Some(u) = &self.public_url
            && !(u.starts_with("http://") || u.starts_with("https://"))
        {
            errors.push(format!("public_url `{u}` must start with http:// or https://"));
        }
        if let Some(auth) = &self.auth {
            if auth.api_keys.keys.is_empty() && auth.jwt.is_none() {
                errors.push(if auth.api_keys.configured {
                    "auth.api_keys resolved to no keys and no jwt is configured; remove the auth block to run without auth".into()
                } else {
                    "auth configures neither api_keys nor jwt; remove the auth block to run without auth".into()
                });
            }
            if let Some(j) = &auth.jwt {
                if j.issuer.trim().is_empty() {
                    errors.push("auth.jwt.issuer is empty".into());
                }
                if j.audience.0.iter().all(|a| a.trim().is_empty()) {
                    errors.push("auth.jwt.audience is empty".into());
                }
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(ServerError::Config(errors.join("; "))) }
    }

    /// Whether JWTs are accepted (the only credential that carries claims).
    pub fn has_jwt(&self) -> bool {
        self.auth.as_ref().is_some_and(|a| a.jwt.is_some())
    }

    /// Resolve a path from the config against [`Self::base_dir`].
    pub fn resolve_path(&self, p: &str) -> PathBuf {
        let path = Path::new(p);
        if path.is_absolute() { path.to_path_buf() } else { self.base_dir.join(path) }
    }
}

/// A `$env.NAME [?? default]` reference: `None` when `s` is not one.
fn env_ref(s: &str) -> Option<Result<(String, Option<String>), String>> {
    let t = s.trim();
    let rest = t.strip_prefix("$env.")?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return Some(Err(format!("`{t}` is not a valid $env reference")));
    }
    let tail = rest[end..].trim();
    if tail.is_empty() {
        return Some(Ok((name.to_string(), None)));
    }
    let Some(def) = tail.strip_prefix("??") else {
        return Some(Err(format!("`{t}`: a $env reference is `$env.NAME` or `$env.NAME ?? \"default\"`")));
    };
    let def = def.trim();
    let unquoted = if def.len() >= 2
        && ((def.starts_with('"') && def.ends_with('"')) || (def.starts_with('\'') && def.ends_with('\'')))
    {
        def[1..def.len() - 1].to_string()
    } else {
        def.to_string()
    };
    Some(Ok((name.to_string(), Some(unquoted))))
}

fn resolve_env(v: &mut Value, path: &str, env: &dyn Fn(&str) -> Option<String>, errors: &mut Vec<String>) {
    match v {
        Value::String(s) => match env_ref(s) {
            None => {}
            Some(Err(e)) => errors.push(format!("{}: {e}", if path.is_empty() { "<root>" } else { path })),
            Some(Ok((name, default))) => match env(&name).or(default) {
                Some(val) => *s = val,
                None => errors.push(format!(
                    "{path}: environment variable `{name}` is not set (use `$env.{name} ?? \"default\"`)"
                )),
            },
        },
        Value::Array(items) => {
            for (i, it) in items.iter_mut().enumerate() {
                resolve_env(it, &format!("{path}[{i}]"), env, errors);
            }
        }
        Value::Object(m) => {
            for (k, it) in m.iter_mut() {
                let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                resolve_env(it, &p, env, errors);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz::tools::PersonSource;
    use rstest::rstest;

    fn parse(src: &str, env: &[(&str, &str)]) -> Result<ServerConfig, ServerError> {
        let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        ServerConfig::from_yaml(src, Path::new("/srv"), &move |k| {
            env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        })
    }

    #[test]
    fn defaults_and_env() {
        let c = parse(
            "agents: [ './a/*/agent.yaml', b.agent.yaml ]\nauth: { api_keys: $env.KEYS }\nlimits: { max_concurrent_runs: $env.MAX ?? \"8\" }\n",
            &[("KEYS", "k1, k2,,")],
        )
        .unwrap();
        assert_eq!(c.listen, "0.0.0.0:8080");
        assert_eq!(c.agents, ["./a/*/agent.yaml", "b.agent.yaml"]);
        assert_eq!(c.limits.max_concurrent_runs, 8);
        assert_eq!(c.limits.per_agent_concurrent_runs, 64);
        assert_eq!(c.limits.max_queued_runs, 1024);
        assert_eq!(c.limits.max_body_bytes, 1024 * 1024);
        let keys: Vec<&str> = c.auth.as_ref().unwrap().api_keys.keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(keys, ["k1", "k2"]);
        assert_eq!(c.shutdown_grace, Dur::from_secs(30));
        assert_eq!(c.events.retention, Dur::from_secs(600));
        assert_eq!(c.resolve_path("x.db"), PathBuf::from("/srv/x.db"));
        assert_eq!(c.protocols, ProtocolsConfig { rest: true, agui: true, a2a: true });
        assert_eq!(c.checkpoints, CheckpointsConfig::default());
        assert!(!c.allow_commands, "commands are refused by default");
        assert!(c.context_from_token.is_empty());
        assert_eq!(c.provide, ProvideConfig::default());
    }

    #[test]
    fn spec_example() {
        let c = parse(
            r#"
listen: 0.0.0.0:8080
agents: [./agents/*/agent.yaml]
checkpoints: { store: sqlite, path: /data/runs.db }
auth:
  api_keys: $env.AGENZ_API_KEYS
  jwt: { issuer: "https://auth.example.com", audience: agenz }
context_from_token: [sub, email]
limits:
  max_concurrent_runs: 256
  per_agent_concurrent_runs: 64
  max_queued_runs: 1024
protocols: { rest: true, agui: true, a2a: true }
allow_commands: false
provide:
  tools:
    send_email: { http: { url: https://mail.internal/send } }
  handlers:
    log_conversation: { http: { url: https://crm.internal/log } }
  people:
    customer: pause
"#,
            &[("AGENZ_API_KEYS", "a,b")],
        )
        .unwrap();
        assert_eq!(c.checkpoints.store, StoreKind::Sqlite);
        assert_eq!(c.checkpoints.path.as_deref(), Some("/data/runs.db"));
        assert_eq!(c.context_from_token, ["sub", "email"]);
        assert!(c.has_jwt());
        assert!(c.provide.tools.contains_key("send_email"));
        assert!(c.provide.handlers.contains_key("log_conversation"));
        assert_eq!(c.provide.people.get("customer"), Some(&PersonSource::Pause));
    }

    #[rstest]
    #[case::short_memory("checkpoints: memory", StoreKind::Memory, None, None)]
    #[case::short_sqlite("checkpoints: sqlite", StoreKind::Sqlite, None, None)]
    #[case::long("checkpoints: { store: sqlite, path: runs.db, keep: 7d }", StoreKind::Sqlite, Some("runs.db"), Some(7 * 86_400))]
    #[case::long_default_store("checkpoints: { keep: 1h }", StoreKind::Memory, None, Some(3600))]
    fn checkpoint_forms(
        #[case] yaml: &str,
        #[case] store: StoreKind,
        #[case] path: Option<&str>,
        #[case] keep_secs: Option<u64>,
    ) {
        let c = parse(&format!("agents: [a.agent.yaml]\n{yaml}\n"), &[]).unwrap();
        assert_eq!(c.checkpoints.store, store);
        assert_eq!(c.checkpoints.path.as_deref(), path);
        assert_eq!(c.checkpoints.keep.map(|d| d.duration().as_secs()), keep_secs);
    }

    #[rstest]
    #[case::exact("x: $env.A", "x", "va")]
    #[case::default_used("x: $env.NOPE ?? \"dflt\"", "x", "dflt")]
    #[case::default_single_quotes("x: \"$env.NOPE ?? 'd2'\"", "x", "d2")]
    #[case::default_ignored_when_set("x: $env.A ?? \"dflt\"", "x", "va")]
    #[case::embedded_is_literal("x: \"Bearer $env.A\"", "x", "Bearer $env.A")]
    fn env_references(#[case] yaml: &str, #[case] key: &str, #[case] want: &str) {
        let mut v = agenz::testing::yaml_value(yaml).unwrap();
        let mut errors = vec![];
        resolve_env(&mut v, "", &|k| (k == "A").then(|| "va".to_string()), &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(v[key], want);
    }

    #[test]
    fn provide_values_come_from_env() {
        let c = parse(
            "agents: [a.agent.yaml]\nprovide:\n  tools:\n    t: { http: { url: $env.URL } }\n",
            &[("URL", "https://t.internal")],
        )
        .unwrap();
        assert_eq!(c.provide.tools["t"].http.as_ref().unwrap()["url"], "https://t.internal");
    }

    #[rstest]
    #[case::missing_env("agents: [a.yaml]\nauth: { api_keys: $env.NOPE }\n", "NOPE")]
    #[case::malformed_env("agents: [a.yaml]\nlisten: \"$env.X junk\"\n", "a $env reference is")]
    #[case::unknown_key("agents: [a.yaml]\nlisten_on: x\n", "listen_on")]
    #[case::no_agents("agents: []\n", "no agent files")]
    #[case::empty_keys("agents: [a.yaml]\nauth: { api_keys: \"\" }\n", "no keys")]
    #[case::empty_auth("agents: [a.yaml]\nauth: { public_agent_cards: true }\n", "neither api_keys nor jwt")]
    #[case::zero_slots("agents: [a.yaml]\nlimits: { max_concurrent_runs: 0 }\n", "max_concurrent_runs")]
    #[case::bad_number("agents: [a.yaml]\nlimits: { max_queued_runs: lots }\n", "non-negative integer")]
    #[case::bad_duration("agents: [a.yaml]\nshutdown_grace: forever\n", "duration")]
    #[case::all_protocols_off(
        "agents: [a.yaml]\nprotocols: { rest: false, agui: false, a2a: false }\n",
        "disables every protocol"
    )]
    #[case::bad_public_url("agents: [a.yaml]\npublic_url: example.com\n", "public_url")]
    #[case::bad_store("agents: [a.yaml]\ncheckpoints: { store: redis }\n", "redis")]
    #[case::bad_store_short("agents: [a.yaml]\ncheckpoints: redis\n", "redis")]
    #[case::old_retention("agents: [a.yaml]\ncheckpoints: { store: sqlite, retention: 7d }\n", "retention")]
    #[case::old_tools("agents: [a.yaml]\ntools: { t: { http: x } }\n", "provide.tools")]
    #[case::old_handlers("agents: [a.yaml]\nhandlers: { h: { http: x } }\n", "provide.handlers")]
    #[case::old_hooks("agents: [a.yaml]\nhooks: { q: defer }\n", "provide.people")]
    #[case::old_human_hook("agents: [a.yaml]\nhuman_hook: defer\n", "provide.people")]
    #[case::old_agent_entry("agents: [{ path: a.yaml }]\n", "string or a list of strings")]
    #[case::provide_unknown_section("agents: [a.yaml]\nprovide: { gateways: {} }\n", "gateways")]
    #[case::provide_bad_person("agents: [a.yaml]\nprovide: { people: { p: slack } }\n", "slack")]
    #[case::bad_allow_commands("agents: [a.yaml]\nallow_commands: maybe\n", "boolean")]
    #[case::empty_claim("agents: [a.yaml]\ncontext_from_token: [sub, \"\"]\n", "context_from_token[1]")]
    #[case::empty_issuer("agents: [a.yaml]\nauth: { jwt: { issuer: \"\", audience: a } }\n", "issuer")]
    #[case::empty_file("", "empty")]
    fn config_errors(#[case] src: &str, #[case] needle: &str) {
        let e = parse(src, &[]).unwrap_err().to_string();
        assert!(e.contains(needle), "`{needle}` not in: {e}");
    }

    #[rstest]
    #[case::csv("api_keys: \"k1,k2\"", vec![("k1", None), ("k2", None)])]
    #[case::list("api_keys: [k1, \"k2,k3\"]", vec![("k1", None), ("k2", None), ("k3", None)])]
    #[case::scoped("api_keys: [k1, { key: k2, agents: [x] }]", vec![("k1", None), ("k2", Some(vec!["x"]))])]
    fn api_key_forms(#[case] auth: &str, #[case] want: Vec<(&str, Option<Vec<&str>>)>) {
        let c = parse(&format!("agents: [a.yaml]\nauth: {{ {auth} }}\n"), &[]).unwrap();
        let got: Vec<(String, Option<Vec<String>>)> =
            c.auth.unwrap().api_keys.keys.into_iter().map(|k| (k.key, k.agents)).collect();
        let want: Vec<(String, Option<Vec<String>>)> = want
            .into_iter()
            .map(|(k, a)| (k.to_string(), a.map(|v| v.into_iter().map(str::to_string).collect())))
            .collect();
        assert_eq!(got, want);
    }

    #[rstest]
    #[case::from_env_string("true", true)]
    #[case::off("off", false)]
    #[case::zero("0", false)]
    fn lenient_booleans(#[case] v: &str, #[case] want: bool) {
        let c = parse(&format!("agents: [a.yaml]\nprotocols: {{ agui: \"{v}\" }}\nallow_commands: \"{v}\"\n"), &[])
            .unwrap();
        assert_eq!(c.protocols.agui, want);
        assert_eq!(c.allow_commands, want);
    }
}
