//! Top-level declarations: gateways, models, people (`ask:`), tools, limits and
//! checkpoints.

use agenz_model::{
    AskId, Channel, CheckpointConfig, DEFAULT_MODEL, DEFAULT_MODEL_RETRIES, DEFAULT_MODEL_TIMEOUT_SECS, DiagCode, Dur,
    GatewayDecl, GatewayKind, Limits, ModelDecl, OnLimit, PersonDecl, Span, StoreKind, ToolDecl, ToolRunner, Ty,
    TypeTable, USER, channel_kind,
};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::LoadOptions;
use crate::diags::{Diags, join};
use crate::env::resolve;
use crate::types::type_word;
use crate::util::{did_you_mean, expect_map, get_dur, get_f64, get_str, get_u32, known_keys, names};
use crate::yaml::{Node, NodeKind};

// ---------------------------------------------------------------------------------
// Gateways

/// Gateways that exist without a `gateways:` block.
pub(crate) const DEFAULT_GATEWAYS: &[&str] = &["openrouter", "anthropic", "openai"];

const OPENAI_URL: &str = "https://api.openai.com/v1";

fn key_var(kind: GatewayKind) -> Option<&'static str> {
    match kind {
        GatewayKind::Openrouter => Some("OPENROUTER_API_KEY"),
        GatewayKind::Anthropic => Some("ANTHROPIC_API_KEY"),
        GatewayKind::Openai => Some("OPENAI_API_KEY"),
        _ => None,
    }
}

/// One of the default gateways, configured from the environment.
pub(crate) fn default_gateway(name: &str, opts: &LoadOptions) -> Option<GatewayDecl> {
    let kind = GatewayKind::parse(name).filter(|_| DEFAULT_GATEWAYS.contains(&name))?;
    let mut g = GatewayDecl { name: name.to_string(), kind, config_src: Map::new(), config: Map::new() };
    fill_defaults(&mut g, opts);
    Some(g)
}

/// Defaults a gateway's resolved config gets when the file leaves them out.
fn fill_defaults(g: &mut GatewayDecl, opts: &LoadOptions) {
    if g.kind == GatewayKind::Openai && g.name == "openai" && !g.config.contains_key("url") {
        g.config.insert("url".into(), Value::String(OPENAI_URL.into()));
    }
    if let Some(var) = key_var(g.kind)
        && !g.config_src.contains_key("api_key")
        && let Some(k) = (opts.env)(var).filter(|k| !k.is_empty())
    {
        g.config.insert("api_key".into(), Value::String(k));
    }
}

fn gateway_keys(kind: GatewayKind) -> &'static [&'static str] {
    match kind {
        GatewayKind::Openrouter | GatewayKind::Anthropic | GatewayKind::Openai => {
            &["type", "api_key", "url", "headers"]
        }
        GatewayKind::Cloudflare => &["type", "account_id", "gateway_id", "provider", "api_key", "token", "headers"],
        GatewayKind::Custom => &["type"],
    }
}

fn gateway_needs(kind: GatewayKind, name: &str) -> &'static [&'static str] {
    match kind {
        GatewayKind::Cloudflare => &["account_id", "gateway_id", "provider", "api_key"],
        GatewayKind::Openai if name != "openai" => &["url"],
        _ => &[],
    }
}

pub(crate) fn gateways(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> IndexMap<String, GatewayDecl> {
    let mut out = IndexMap::new();
    let Some(node) = node else { return out };
    let Some(entries) = expect_map(node, "gateways", d) else { return out };
    for (name, kspan, g) in entries {
        let path = join("gateways", name);
        if !agenz_model::ids::is_ident(name) && !agenz_model::ids::is_agent_name(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid gateway name"));
            continue;
        }
        if expect_map(g, &path, d).is_none() {
            continue;
        }
        let kind = match get_str(g, "type", &path, d) {
            Some(t) => match GatewayKind::parse(&t) {
                Some(k) => k,
                None => {
                    let all: Vec<&str> = GatewayKind::ALL.iter().map(GatewayKind::as_str).collect();
                    d.at(
                        DiagCode::Parse,
                        &join(&path, "type"),
                        g.get("type").unwrap_or(g),
                        format!("unknown gateway type `{t}` (expected {}){}", all.join(", "), did_you_mean(&t, &all)),
                    );
                    continue;
                }
            },
            None if g.get("type").is_some() => continue,
            None => match GatewayKind::parse(name).filter(|_| DEFAULT_GATEWAYS.contains(&name.as_str())) {
                Some(k) => k,
                None => {
                    d.at(
                        DiagCode::Parse,
                        &path,
                        g,
                        "`type` is required: openrouter, anthropic, openai, cloudflare or custom",
                    );
                    continue;
                }
            },
        };
        known_keys(g, &path, gateway_keys(kind), d);
        let mut config_src = match g.to_json() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        config_src.remove("type");
        let mut config = Map::new();
        let mut ok = true;
        for (k, _, v) in g.as_map().unwrap_or_default() {
            if k == "type" {
                continue;
            }
            match resolve(v, &join(&path, k), opts, d) {
                Some(Value::Null) => {}
                Some(x) => {
                    config.insert(k.clone(), x);
                }
                None => ok = false,
            }
        }
        for k in gateway_needs(kind, name) {
            if !config_src.contains_key(*k) {
                d.at(DiagCode::Parse, &path, g, format!("a `{}` gateway needs `{k}`", kind.as_str()));
                ok = false;
            }
        }
        if !ok {
            continue;
        }
        let mut decl = GatewayDecl { name: name.clone(), kind, config_src, config };
        fill_defaults(&mut decl, opts);
        out.insert(name.clone(), decl);
    }
    out
}

// ---------------------------------------------------------------------------------
// Models

/// `model:` or `models:`. Gateways named by `via:` must exist (declared or default);
/// default gateways a model uses are added to `gateways`.
pub(crate) fn models(
    root: &Node,
    gateways: &mut IndexMap<String, GatewayDecl>,
    opts: &LoadOptions,
    d: &mut Diags,
) -> IndexMap<String, ModelDecl> {
    let mut out = IndexMap::new();
    let base = |name: &str, model: String| ModelDecl {
        name: name.to_string(),
        model,
        gateway: "openrouter".into(),
        params: Map::new(),
        timeout: Dur::from_secs(DEFAULT_MODEL_TIMEOUT_SECS),
        retries: DEFAULT_MODEL_RETRIES,
        fallback: vec![],
    };
    match (root.get("model"), root.get("models")) {
        (Some(_), Some(m)) => {
            d.at(DiagCode::Parse, "models", m, "use `model` (one model) or `models` (named models), not both");
            return out;
        }
        (Some(m), None) => match m.as_str() {
            Some(s) if !s.trim().is_empty() => {
                out.insert(DEFAULT_MODEL.to_string(), base(DEFAULT_MODEL, s.trim().to_string()));
            }
            _ => {
                d.at(DiagCode::Parse, "model", m, "`model` is a model id, like `anthropic/claude-haiku-5-5`");
                return out;
            }
        },
        (None, Some(node)) => {
            let Some(entries) = expect_map(node, "models", d) else { return out };
            for (name, kspan, m) in entries {
                let path = join("models", name);
                if !agenz_model::ids::is_ident(name) {
                    d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid model name"));
                    continue;
                }
                if let Some(s) = m.as_str() {
                    out.insert(name.clone(), base(name, s.trim().to_string()));
                    continue;
                }
                if expect_map(m, &path, d).is_none() {
                    continue;
                }
                known_keys(m, &path, &["use", "via", "temperature", "max_tokens", "timeout", "retries", "fallback"], d);
                let Some(model) = get_str(m, "use", &path, d) else {
                    if m.get("use").is_none() {
                        d.at(DiagCode::Parse, &path, m, "`use` is required: the provider's model id");
                    }
                    continue;
                };
                let mut decl = base(name, model);
                if let Some(v) = get_str(m, "via", &path, d) {
                    decl.gateway = v;
                }
                if let Some(t) = get_f64(m, "temperature", &path, d) {
                    decl.params.insert("temperature".into(), json!(t));
                }
                if let Some(t) = get_u32(m, "max_tokens", &path, d) {
                    decl.params.insert("max_tokens".into(), json!(t));
                }
                if let Some(t) = get_dur(m, "timeout", &path, d) {
                    decl.timeout = t;
                }
                if let Some(r) = get_u32(m, "retries", &path, d) {
                    decl.retries = r;
                }
                if let Some(f) = m.get("fallback")
                    && let Some(list) = names(f, &join(&path, "fallback"), "a model name", d)
                {
                    decl.fallback = list.into_iter().map(|(n, _)| n).collect();
                }
                out.insert(name.clone(), decl);
            }
        }
        (None, None) => {}
    }
    // Gateways and fallbacks.
    let model_names: Vec<String> = out.keys().cloned().collect();
    for (name, m) in &out {
        let path = if root.get("model").is_some() { "model".to_string() } else { join("models", name) };
        let at = root.get("models").and_then(|n| n.get(name)).or(root.get("model")).unwrap_or(root);
        if !gateways.contains_key(&m.gateway) {
            match default_gateway(&m.gateway, opts) {
                Some(g) => {
                    gateways.insert(m.gateway.clone(), g);
                }
                None => {
                    let mut known: Vec<String> = gateways.keys().cloned().collect();
                    known.extend(DEFAULT_GATEWAYS.iter().map(|s| s.to_string()));
                    d.at(
                        DiagCode::UnknownName,
                        &join(&path, "via"),
                        at.get("via").unwrap_or(at),
                        format!(
                            "no gateway named `{}`: declare it under `gateways:`, or use openrouter, anthropic or openai{}",
                            m.gateway,
                            did_you_mean(&m.gateway, &known)
                        ),
                    );
                }
            }
        }
        for f in &m.fallback {
            if f == name {
                d.at(DiagCode::Parse, &join(&path, "fallback"), at, format!("`{name}` cannot fall back to itself"));
            } else if !model_names.contains(f) {
                d.at(
                    DiagCode::UnknownName,
                    &join(&path, "fallback"),
                    at.get("fallback").unwrap_or(at),
                    format!("no model named `{f}`{}", did_you_mean(f, &model_names)),
                );
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------
// People

/// The `ask:` block. Without one, the implicit `user`.
pub(crate) fn people(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> IndexMap<String, PersonDecl> {
    let mut out = IndexMap::new();
    let Some(node) = node else {
        out.insert(
            USER.to_string(),
            PersonDecl {
                name: USER.to_string(),
                channel: Channel { kind: channel_kind::PAUSE.into(), config_src: Value::Null, config: Value::Null },
                implicit: true,
            },
        );
        return out;
    };
    let Some(entries) = expect_map(node, "ask", d) else { return out };
    for (name, kspan, p) in entries {
        let path = join("ask", name);
        if !agenz_model::ids::is_ident(name) {
            d.push(
                DiagCode::Parse,
                &path,
                Some(*kspan),
                format!("`{name}` is not a valid name (letters, digits, `_`)"),
            );
            continue;
        }
        let simple = |kind: &str| Channel { kind: kind.into(), config_src: Value::Null, config: Value::Null };
        let channel = match &p.kind {
            NodeKind::Null => simple(channel_kind::APP),
            NodeKind::Str(s) if s == channel_kind::PAUSE || s == channel_kind::CLI => simple(s),
            NodeKind::Map(keys) if keys.is_empty() => simple(channel_kind::APP),
            NodeKind::Map(keys) if keys.len() == 1 => {
                let (kind, kspan, c) = &keys[0];
                let cpath = join(&path, kind);
                if !agenz_model::ids::is_ident(kind) {
                    d.push(DiagCode::Parse, &cpath, Some(*kspan), format!("`{kind}` is not a valid channel kind"));
                    continue;
                }
                if kind == channel_kind::APP || kind == channel_kind::PAUSE || kind == channel_kind::CLI {
                    d.push(
                        DiagCode::Parse,
                        &cpath,
                        Some(*kspan),
                        format!("write `{name}: {}` (it takes no settings)", if kind == "app" { "{}" } else { kind }),
                    );
                    continue;
                }
                let mut config_src = c.to_json();
                let Some(mut config) = resolve(c, &cpath, opts, d) else { continue };
                if kind == channel_kind::HTTP {
                    // `http: <url>` is short for `{ url: <url> }`.
                    if let (Value::String(src), Value::String(url)) = (&config_src, &config) {
                        (config_src, config) = (json!({ "url": src }), json!({ "url": url }));
                    }
                    if !http_url(c, &cpath, &config, d) {
                        continue;
                    }
                }
                Channel { kind: kind.clone(), config_src, config }
            }
            NodeKind::Map(keys) => {
                let kinds: Vec<&str> = keys.iter().map(|(k, _, _)| k.as_str()).collect();
                d.push(
                    DiagCode::Parse,
                    &join(&path, kinds[1]),
                    Some(keys[1].1),
                    format!("`{name}` lists {} channels ({}); a person has one", kinds.len(), kinds.join(", ")),
                );
                continue;
            }
            _ => {
                d.at(
                    DiagCode::Parse,
                    &path,
                    p,
                    "expected `{}` (the app delivers it), `pause`, `cli`, or a channel such as `http: <url>`",
                );
                continue;
            }
        };
        out.insert(name.clone(), PersonDecl { name: name.clone(), channel, implicit: false });
    }
    out
}

/// What the file format requires of an `http` channel or runner: an http(s) `url`.
pub(crate) fn http_url(node: &Node, path: &str, config: &Value, d: &mut Diags) -> bool {
    let at = node.get("url").unwrap_or(node);
    let problem = match config {
        Value::Object(o) => match o.get("url") {
            None => Some("`url` is required".to_string()),
            Some(Value::String(u)) if u.starts_with("http://") || u.starts_with("https://") => None,
            Some(Value::String(u)) => Some(format!("`{u}` is not an http(s) URL")),
            Some(_) => Some("`url` must be text".to_string()),
        },
        _ => Some("expected a URL, or a mapping with a `url`".to_string()),
    };
    match problem {
        Some(m) => {
            d.at(DiagCode::Parse, path, at, m);
            false
        }
        None => true,
    }
}

// ---------------------------------------------------------------------------------
// Tools

/// A tool's `confirm:`, compiled once the state is known.
pub(crate) struct ConfirmSpec<'n> {
    pub tool: String,
    pub people: Vec<(String, Span)>,
    /// The long form's `{ person: question }`; empty: the default question.
    pub questions: Vec<(String, &'n Node)>,
    pub path: String,
    pub node: &'n Node,
}

/// The id of a tool's confirmation in `Program::asks`.
pub(crate) fn confirm_id(tool: &str) -> AskId {
    AskId::new(format!("confirm:{tool}"))
}

const TOOL_KEYS: &[&str] =
    &["description", "input", "command", "cwd", "env", "http", "mcp", "timeout", "retries", "confirm"];

pub(crate) fn tools<'n>(
    node: Option<&'n Node>,
    types: &TypeTable,
    opts: &LoadOptions,
    d: &mut Diags,
) -> (IndexMap<String, ToolDecl>, Vec<ConfirmSpec<'n>>) {
    let mut out = IndexMap::new();
    let mut confirms = vec![];
    let Some(node) = node else { return (out, confirms) };
    let Some(entries) = expect_map(node, "tools", d) else { return (out, confirms) };
    for (name, kspan, t) in entries {
        let path = join("tools", name);
        if !agenz_model::ids::is_ident(name) && !agenz_model::ids::is_agent_name(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid tool name"));
            continue;
        }
        if t.is_null() {
            out.insert(name.clone(), app_tool(name));
            continue;
        }
        if expect_map(t, &path, d).is_none() {
            continue;
        }
        known_keys(t, &path, TOOL_KEYS, d);
        let description = get_str(t, "description", &path, d);
        let input = t.get("input").and_then(|n| type_word(n, &join(&path, "input"), types, d));
        let runners: Vec<&str> = ["command", "http", "mcp"].into_iter().filter(|k| t.get(k).is_some()).collect();
        if runners.len() > 1 {
            d.at(
                DiagCode::Parse,
                &path,
                t,
                format!(
                    "a tool runs one way: it has {}",
                    runners.iter().map(|r| format!("`{r}`")).collect::<Vec<_>>().join(" and ")
                ),
            );
            continue;
        }
        for k in ["cwd", "env"] {
            if t.get(k).is_some() && runners.first() != Some(&"command") {
                d.at(
                    DiagCode::Parse,
                    &join(&path, k),
                    t.get(k).unwrap_or(t),
                    format!("`{k}` is only used with `command`"),
                );
            }
        }
        let (runner, config_src, config) = match runners.first().copied() {
            None => (ToolRunner::App, Value::Null, Value::Null),
            // A config that does not resolve is reported; the tool stays declared, so steps
            // using it are not reported as naming an unknown tool too.
            Some("command") => {
                let Some((src, cfg)) = command(t, &path, opts, d) else {
                    out.insert(name.clone(), app_tool(name));
                    continue;
                };
                (ToolRunner::Command, src, cfg)
            }
            Some(kind) => {
                let c = t.get(kind).expect("present");
                let cpath = join(&path, kind);
                let mut src = c.to_json();
                let Some(mut cfg) = resolve(c, &cpath, opts, d) else {
                    out.insert(name.clone(), app_tool(name));
                    continue;
                };
                if let (Value::String(s), Value::String(u)) = (&src, &cfg) {
                    let key = if kind == "http" { "url" } else { "server" };
                    (src, cfg) = (json!({ key: s }), json!({ key: u }));
                }
                if kind == "http" {
                    if !http_url(c, &cpath, &cfg, d) {
                        continue;
                    }
                    (ToolRunner::Http, src, cfg)
                } else {
                    match &cfg {
                        Value::Object(o) if o.contains_key("server") || o.contains_key("command") => {}
                        _ => {
                            d.at(
                                DiagCode::Parse,
                                &cpath,
                                c,
                                "`mcp` needs a `server` URL or a `command` that starts it",
                            );
                            continue;
                        }
                    }
                    (ToolRunner::Mcp, src, cfg)
                }
            }
        };
        let timeout = get_dur(t, "timeout", &path, d);
        let retries = get_u32(t, "retries", &path, d).unwrap_or(0);
        let mut confirm = None;
        if let Some(c) = t.get("confirm") {
            let cpath = join(&path, "confirm");
            let spec = match &c.kind {
                NodeKind::Str(_) | NodeKind::Seq(_) => {
                    names(c, &cpath, "a person's name", d).map(|people| (people, vec![]))
                }
                NodeKind::Map(_) if c.get("ask").is_some() || c.get("question").is_some() => {
                    let who = c.get("ask").unwrap_or(c);
                    let m = format!(
                        "`confirm`'s long form names each person with their question: {}",
                        crate::util::map_form("confirm", who)
                    );
                    d.at(DiagCode::Parse, &cpath, c, m);
                    None
                }
                NodeKind::Map(_) => {
                    let wrong = "`confirm` is a person's name, or `{ person: question }`";
                    crate::util::person_words(c, &cpath, DiagCode::Parse, wrong, d).map(|w| {
                        let people = w.iter().map(|(p, s, _)| (p.clone(), *s)).collect();
                        (people, w.into_iter().map(|(p, _, q)| (p, q)).collect())
                    })
                }
                _ => {
                    d.at(DiagCode::Parse, &cpath, c, "`confirm` is a person's name, or `{ person: question }`");
                    None
                }
            };
            if let Some((people, questions)) = spec {
                confirm = Some(confirm_id(name));
                confirms.push(ConfirmSpec { tool: name.clone(), people, questions, path: cpath, node: c });
            }
        }
        out.insert(
            name.clone(),
            ToolDecl { name: name.clone(), description, input, runner, config_src, config, timeout, retries, confirm },
        );
    }
    (out, confirms)
}

fn app_tool(name: &str) -> ToolDecl {
    ToolDecl {
        name: name.to_string(),
        description: None,
        input: None,
        runner: ToolRunner::App,
        config_src: Value::Null,
        config: Value::Null,
        timeout: None,
        retries: 0,
        confirm: None,
    }
}

/// `command: [...]`, `cwd:`, `env: [...]`.
fn command(t: &Node, path: &str, opts: &LoadOptions, d: &mut Diags) -> Option<(Value, Value)> {
    let c = t.get("command")?;
    let cpath = join(path, "command");
    let ok_list = match &c.kind {
        NodeKind::Seq(items) => !items.is_empty() && items.iter().all(|i| i.as_str().is_some()),
        _ => false,
    };
    if !ok_list {
        d.at(DiagCode::Parse, &cpath, c, "`command` is a list: the program, then its arguments (no shell)");
        return None;
    }
    let mut src = Map::new();
    let mut cfg = Map::new();
    src.insert("command".into(), c.to_json());
    cfg.insert("command".into(), resolve(c, &cpath, opts, d)?);
    if let Some(cwd) = t.get("cwd") {
        src.insert("cwd".into(), cwd.to_json());
        match resolve(cwd, &join(path, "cwd"), opts, d)? {
            Value::String(s) => {
                cfg.insert("cwd".into(), Value::String(s));
            }
            _ => {
                d.at(DiagCode::Parse, &join(path, "cwd"), cwd, "`cwd` is a folder path");
                return None;
            }
        }
    }
    if let Some(env) = t.get("env") {
        let list = names(env, &join(path, "env"), "an environment variable name", d)?;
        let vars: Vec<Value> = list.into_iter().map(|(n, _)| Value::String(n)).collect();
        src.insert("env".into(), Value::Array(vars.clone()));
        cfg.insert("env".into(), Value::Array(vars));
    }
    Some((Value::Object(src), Value::Object(cfg)))
}

// ---------------------------------------------------------------------------------
// Limits and checkpoints

pub(crate) fn limits(node: Option<&Node>, d: &mut Diags) -> Limits {
    let mut l = Limits::default();
    let Some(node) = node else { return l };
    if expect_map(node, "limits", d).is_none() {
        return l;
    }
    known_keys(node, "limits", &["max_steps", "max_runs", "timeout", "step_timeout", "wait_timeout", "on_limit"], d);
    if let Some(n) = get_u32(node, "max_runs", "limits", d) {
        if n == 0 {
            d.at(
                DiagCode::Parse,
                "limits.max_runs",
                node.get("max_runs").unwrap_or(node),
                "`max_runs` must be at least 1",
            );
        } else {
            l.max_runs = n;
        }
    }
    if let Some(n) = get_u32(node, "max_steps", "limits", d) {
        if n == 0 {
            d.at(
                DiagCode::Parse,
                "limits.max_steps",
                node.get("max_steps").unwrap_or(node),
                "`max_steps` must be at least 1",
            );
        } else {
            l.max_steps = n;
        }
    }
    if let Some(x) = get_dur(node, "timeout", "limits", d) {
        l.timeout = x;
    }
    if let Some(x) = get_dur(node, "step_timeout", "limits", d) {
        l.step_timeout = x;
    }
    if let Some(x) = get_dur(node, "wait_timeout", "limits", d) {
        l.wait_timeout = x;
    }
    match get_str(node, "on_limit", "limits", d).as_deref() {
        None => {}
        Some("fail") => l.on_limit = OnLimit::Fail,
        Some("stop") => l.on_limit = OnLimit::Stop,
        Some(other) => d.at(
            DiagCode::Parse,
            "limits.on_limit",
            node.get("on_limit").unwrap_or(node),
            format!("`on_limit` is `fail` or `stop`, not `{other}`"),
        ),
    }
    l
}

/// `checkpoints:` and whether the file itself chose the memory store.
pub(crate) fn checkpoints(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> (Option<CheckpointConfig>, bool) {
    let Some(node) = node else { return (None, false) };
    let store_of = |s: &str, at: &Node, path: &str, d: &mut Diags| match s {
        "memory" => Some(StoreKind::Memory),
        "sqlite" => Some(StoreKind::Sqlite),
        "host" => Some(StoreKind::Host),
        other => {
            d.at(DiagCode::Parse, path, at, format!("unknown store `{other}` (expected memory or sqlite)"));
            None
        }
    };
    if let Some(s) = node.as_str() {
        return match store_of(s, node, "checkpoints", d) {
            Some(store) => (Some(CheckpointConfig { store, path: None, keep: None }), store == StoreKind::Memory),
            None => (None, false),
        };
    }
    if expect_map(node, "checkpoints", d).is_none() {
        return (None, false);
    }
    known_keys(node, "checkpoints", &["store", "path", "keep"], d);
    let store = match get_str(node, "store", "checkpoints", d) {
        Some(s) => match store_of(&s, node.get("store").unwrap_or(node), "checkpoints.store", d) {
            Some(k) => k,
            None => return (None, false),
        },
        None => StoreKind::Memory,
    };
    let path = match node.get("path") {
        None => None,
        Some(p) => match resolve(p, "checkpoints.path", opts, d) {
            Some(Value::String(s)) => Some(s),
            Some(Value::Null) | None => None,
            Some(_) => {
                d.at(DiagCode::Parse, "checkpoints.path", p, "`path` is a file path");
                None
            }
        },
    };
    if node.get("path").is_some() && store != StoreKind::Sqlite {
        d.at(DiagCode::Parse, "checkpoints.path", node, "`path` is only used with `store: sqlite`");
    }
    let keep = get_dur(node, "keep", "checkpoints", d);
    let pinned_memory = store == StoreKind::Memory;
    (Some(CheckpointConfig { store, path, keep }), pinned_memory)
}

/// A tool's input record fields, bound as `$field` in its confirmation question.
pub(crate) fn input_fields(types: &TypeTable, input: Option<&Ty>) -> IndexMap<String, Ty> {
    input.and_then(|t| types.record_of(t)).map(|r| r.fields.clone()).unwrap_or_default()
}
