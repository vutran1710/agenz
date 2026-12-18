//! Top-level sections other than `types`, `state` and `steps`: gateways, models,
//! limits, checkpoints, requires, and `$env` resolution of config values.

use std::borrow::Cow;

use agenz_expr::{Compiler, Scope, TypeEnv};
use agenz_model::{
    AdapterKind, Backoff, CALLER, Channel, CheckpointConfig, DiagCode, Dur, GatewayDecl, HumanDecl, Limits, ModelDecl,
    ModelTarget, OnLimit, RetryPolicy, StepId, StoreKind, ToolContract, Ty, TypeTable,
};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};

use crate::LoadOptions;
use crate::diags::{Diags, join};
use crate::types::{Resolver, value_type};
use crate::yaml::{Node, NodeKind};

/// Check that a mapping has only known keys; report the rest as `Parse`.
pub(crate) fn known_keys(node: &Node, path: &str, keys: &[&str], d: &mut Diags) {
    if let Some(entries) = node.as_map() {
        for (k, span, _) in entries {
            if !keys.contains(&k.as_str()) {
                let hint = closest(k, keys).map(|c| format!(" (did you mean `{c}`?)")).unwrap_or_default();
                d.push(DiagCode::Parse, &join(path, k), Some(*span), format!("unknown key `{k}`{hint}"));
            }
        }
    }
}

fn closest<'a>(k: &str, keys: &[&'a str]) -> Option<&'a str> {
    keys.iter().copied().filter(|c| edit_distance(k, c) <= 2).min_by_key(|c| edit_distance(k, c))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

pub(crate) fn expect_map<'n>(
    node: &'n Node,
    path: &str,
    d: &mut Diags,
) -> Option<&'n [(String, agenz_model::Span, Node)]> {
    match node.as_map() {
        Some(m) => Some(m),
        None => {
            d.at(DiagCode::Parse, path, node, format!("expected a mapping, found {}", node.kind_name()));
            None
        }
    }
}

pub(crate) fn get_str(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<String> {
    let v = node.get(key)?;
    match &v.kind {
        NodeKind::Str(s) => Some(s.clone()),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be a string, found {}", v.kind_name()));
            None
        }
    }
}

pub(crate) fn get_u32(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<u32> {
    let v = node.get(key)?;
    match &v.kind {
        NodeKind::Int(i) if *i >= 0 && *i <= u32::MAX as i64 => Some(*i as u32),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be a non-negative integer"));
            None
        }
    }
}

pub(crate) fn get_bool(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<bool> {
    let v = node.get(key)?;
    match &v.kind {
        NodeKind::Bool(b) => Some(*b),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be true or false"));
            None
        }
    }
}

pub(crate) fn get_dur(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<Dur> {
    let v = node.get(key)?;
    let text = v.scalar_text().unwrap_or_default();
    match Dur::parse(&text) {
        Ok(x) => Some(x),
        Err(e) => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("invalid duration `{text}`: {e}"));
            None
        }
    }
}

/// Parse `fail | end | <step>`.
pub(crate) fn on_limit(node: &Node, path: &str, d: &mut Diags) -> Option<OnLimit> {
    match node.as_str() {
        Some("fail") => Some(OnLimit::Fail),
        Some("end") => Some(OnLimit::End),
        Some(s) if agenz_model::ids::is_ident(s) => Some(OnLimit::Goto(StepId::new(s))),
        _ => {
            d.at(DiagCode::Parse, path, node, "expected `fail`, `end` or a step id");
            None
        }
    }
}

// ---------------------------------------------------------------------------------
// `$env` resolution

struct EnvScope<'a> {
    env: &'a dyn Fn(&str) -> Option<String>,
    null: Value,
}

impl Scope for EnvScope<'_> {
    fn field(&self, _: &str) -> Option<Cow<'_, Value>> {
        None
    }
    fn input(&self) -> &Value {
        &self.null
    }
    fn run_id(&self) -> String {
        String::new()
    }
    fn steps(&self) -> u32 {
        0
    }
    fn caller(&self) -> Option<String> {
        None
    }
    fn visits(&self, _: &str) -> u32 {
        0
    }
    fn all_visits(&self) -> Map<String, Value> {
        Map::new()
    }
    fn env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }
    fn local(&self, _: &str) -> Option<Cow<'_, Value>> {
        None
    }
}

/// Resolve a config value: strings that are expressions (`$env.X ?? "d"`) are
/// evaluated, strings with `{{` are rendered, everything else is literal. Only `$env`
/// may be referenced. Returns `None` after reporting a problem.
pub(crate) fn resolve_config(node: &Node, path: &str, opts: &LoadOptions, d: &mut Diags) -> Option<Value> {
    match &node.kind {
        NodeKind::Str(s) => {
            let is_expr = agenz_expr::is_expression_text(s) && !s.contains("{{");
            let is_tmpl = s.contains("{{");
            if !is_expr && !is_tmpl {
                return Some(Value::String(agenz_expr::unescape_literal(s)));
            }
            let types = TypeTable::default();
            let empty: IndexMap<String, Ty> = IndexMap::new();
            let steps: IndexSet<String> = IndexSet::new();
            let env = TypeEnv::new(&types, &empty, &empty, &steps);
            let mut c = Compiler::new();
            let scope = EnvScope { env: opts.env, null: Value::Null };
            let result = if is_tmpl {
                match c.template(s, &env) {
                    Ok(id) => c.finish().render(id, &scope).map(Value::String),
                    Err(e) => {
                        d.expr(path, node, s, &e);
                        return None;
                    }
                }
            } else {
                match c.expr(s, &env) {
                    Ok((id, _)) => c.finish().eval(id, &scope),
                    Err(e) => {
                        d.expr(path, node, s, &e);
                        return None;
                    }
                }
            };
            match result {
                Ok(v) => Some(v),
                Err(e) if !opts.strict_env => {
                    let _ = e;
                    Some(Value::Null)
                }
                Err(e) => {
                    d.at(
                        DiagCode::UnknownField,
                        path,
                        node,
                        format!("{e} (give a default with `$env.NAME ?? \"value\"`)"),
                    );
                    None
                }
            }
        }
        NodeKind::Map(entries) => {
            let mut m = Map::new();
            let mut ok = true;
            for (k, _, v) in entries {
                match resolve_config(v, &join(path, k), opts, d) {
                    Some(x) => {
                        if !x.is_null() {
                            m.insert(k.clone(), x);
                        }
                    }
                    None => ok = false,
                }
            }
            ok.then_some(Value::Object(m))
        }
        NodeKind::Seq(items) => {
            let mut out = vec![];
            let mut ok = true;
            for (i, v) in items.iter().enumerate() {
                match resolve_config(v, &format!("{path}[{i}]"), opts, d) {
                    Some(x) => out.push(x),
                    None => ok = false,
                }
            }
            ok.then_some(Value::Array(out))
        }
        _ => Some(node.to_json()),
    }
}

// ---------------------------------------------------------------------------------
// gateways and models

/// Built-in gateway names that need no declaration.
pub(crate) fn builtin_gateway(name: &str, opts: &LoadOptions) -> Option<GatewayDecl> {
    let (adapter, var, base_url) = match name {
        "openrouter" => (AdapterKind::Openrouter, "OPENROUTER_API_KEY", None),
        "anthropic" => (AdapterKind::Anthropic, "ANTHROPIC_API_KEY", None),
        "openai" => (AdapterKind::OpenaiCompatible, "OPENAI_API_KEY", Some("https://api.openai.com/v1")),
        _ => return None,
    };
    let mut config_src = Map::new();
    let mut config = Map::new();
    if let Some(url) = base_url {
        config_src.insert("base_url".into(), Value::String(url.into()));
        config.insert("base_url".into(), Value::String(url.into()));
    }
    config_src.insert("api_key".into(), Value::String(format!("$env.{var}")));
    if let Some(key) = (opts.env)(var).filter(|k| !k.is_empty()) {
        config.insert("api_key".into(), Value::String(key));
    }
    Some(GatewayDecl { name: name.to_string(), adapter, config_src, config, handler: None })
}

const REQUIRED_CONFIG: &[(AdapterKind, &[&str])] = &[
    (AdapterKind::OpenaiCompatible, &["base_url"]),
    (AdapterKind::Anthropic, &["api_key"]),
    (AdapterKind::Openrouter, &["api_key"]),
    (AdapterKind::CloudflareAiGateway, &["account_id", "gateway_id", "provider"]),
];

pub(crate) fn gateways(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> IndexMap<String, GatewayDecl> {
    let mut out = IndexMap::new();
    let Some(node) = node else { return out };
    let Some(entries) = expect_map(node, "gateways", d) else { return out };
    for (name, kspan, g) in entries {
        let path = join("gateways", name);
        if !agenz_model::ids::is_agent_name(name) && !agenz_model::ids::is_ident(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid gateway name"));
            continue;
        }
        if expect_map(g, &path, d).is_none() {
            continue;
        }
        known_keys(g, &path, &["adapter", "config", "handler"], d);
        let Some(adapter_s) = get_str(g, "adapter", &path, d) else {
            if g.get("adapter").is_none() {
                d.at(DiagCode::Parse, &path, g, "`adapter` is required");
            }
            continue;
        };
        let Some(adapter) = AdapterKind::parse(&adapter_s) else {
            d.at(
                DiagCode::Parse,
                &join(&path, "adapter"),
                g.get("adapter").unwrap_or(g),
                format!(
                    "unknown adapter `{adapter_s}` (expected openai_compatible, anthropic, openrouter, cloudflare_ai_gateway or custom)"
                ),
            );
            continue;
        };
        let handler = get_str(g, "handler", &path, d);
        if adapter == AdapterKind::Custom && handler.is_none() {
            d.at(DiagCode::Parse, &path, g, "a `custom` gateway needs a `handler`");
            continue;
        }
        let (config_src, config) = match g.get("config") {
            None => (Map::new(), Map::new()),
            Some(c) => {
                let cpath = join(&path, "config");
                if expect_map(c, &cpath, d).is_none() {
                    continue;
                }
                let src = match c.to_json() {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                let resolved = match resolve_config(c, &cpath, opts, d) {
                    Some(Value::Object(m)) => m,
                    _ => continue,
                };
                (src, resolved)
            }
        };
        if let Some((_, keys)) = REQUIRED_CONFIG.iter().find(|(k, _)| *k == adapter) {
            for k in *keys {
                if !config_src.contains_key(*k) {
                    d.at(
                        DiagCode::Parse,
                        &join(&path, "config"),
                        g,
                        format!("adapter `{adapter_s}` needs `config.{k}`"),
                    );
                }
            }
        }
        out.insert(name.clone(), GatewayDecl { name: name.clone(), adapter, config_src, config, handler });
    }
    out
}

fn model_target(
    node: &Node,
    path: &str,
    gateways: &mut IndexMap<String, GatewayDecl>,
    opts: &LoadOptions,
    d: &mut Diags,
) -> Option<ModelTarget> {
    let gateway = get_str(node, "gateway", path, d);
    let model = get_str(node, "model", path, d);
    let (Some(gateway), Some(model)) = (gateway, model) else {
        if node.get("gateway").is_none() || node.get("model").is_none() {
            d.at(DiagCode::Parse, path, node, "`gateway` and `model` are required");
        }
        return None;
    };
    if !gateways.contains_key(&gateway) {
        match builtin_gateway(&gateway, opts) {
            Some(g) => {
                gateways.insert(gateway.clone(), g);
            }
            None => {
                d.at(
                    DiagCode::UnknownField,
                    &join(path, "gateway"),
                    node.get("gateway").unwrap_or(node),
                    format!("unknown gateway `{gateway}` (declare it under `gateways`, or use openrouter, anthropic or openai)"),
                );
                return None;
            }
        }
    }
    Some(ModelTarget { gateway, model })
}

/// `retry: { attempts, backoff }` under `node`, starting from `base`.
fn retry_policy(node: &Node, path: &str, base: RetryPolicy, d: &mut Diags) -> RetryPolicy {
    let mut retry = base;
    if let Some(r) = node.get("retry") {
        let rpath = join(path, "retry");
        if expect_map(r, &rpath, d).is_some() {
            known_keys(r, &rpath, &["attempts", "backoff"], d);
            if let Some(a) = get_u32(r, "attempts", &rpath, d) {
                retry.attempts = a;
            }
            match get_str(r, "backoff", &rpath, d).as_deref() {
                None => {}
                Some("exponential") => retry.backoff = Backoff::Exponential,
                Some("fixed") => retry.backoff = Backoff::Fixed,
                Some(other) => d.at(
                    DiagCode::Parse,
                    &join(&rpath, "backoff"),
                    r,
                    format!("unknown backoff `{other}` (expected exponential or fixed)"),
                ),
            }
        }
    }
    retry
}

/// `humans:`: the people an agent can ask by name.
pub(crate) fn humans(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> IndexMap<String, HumanDecl> {
    let mut out = IndexMap::new();
    let Some(node) = node else { return out };
    let Some(entries) = expect_map(node, "humans", d) else { return out };
    for (name, kspan, h) in entries {
        let path = join("humans", name);
        if !agenz_model::ids::is_ident(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid name"));
            continue;
        }
        if name == CALLER {
            d.push(
                DiagCode::Parse,
                &path,
                Some(*kspan),
                "`caller` is reserved: a plain `ask(...)` already asks the run's caller",
            );
            continue;
        }
        // `moderator:` with nothing under it is a human the host answers for.
        if matches!(h.kind, NodeKind::Null) {
            out.insert(name.clone(), HumanDecl { name: name.clone(), channel: None });
            continue;
        }
        let Some(keys) = expect_map(h, &path, d) else { continue };
        // One channel per person: the key names its kind.
        let mut channel = None;
        match keys {
            [] => {}
            [(kind, kspan, c)] => {
                // The config is opaque here: the channel serving `kind` checks it when
                // the agent is built. Only `$env` is resolved.
                let cpath = join(&path, kind);
                if !agenz_model::ids::is_ident(kind) {
                    d.push(DiagCode::Parse, &cpath, Some(*kspan), format!("`{kind}` is not a valid channel kind"));
                    continue;
                }
                let mut config_src = c.to_json();
                let Some(mut config) = resolve_config(c, &cpath, opts, d) else { continue };
                if kind == "http" {
                    // `http` needs at least a URL; `http: <url>` is short for `{ url: <url> }`.
                    if let (Value::String(src), Value::String(url)) = (&config_src, &config) {
                        (config_src, config) = (json!({ "url": src }), json!({ "url": url }));
                    }
                    if !http_url(c, &cpath, &config, d) {
                        continue;
                    }
                }
                channel = Some(Channel { kind: kind.clone(), config_src, config });
            }
            [_, (second, kspan, _), ..] => {
                let kinds: Vec<&str> = keys.iter().map(|(k, _, _)| k.as_str()).collect();
                d.push(
                    DiagCode::Parse,
                    &join(&path, second),
                    Some(*kspan),
                    format!("`{name}` lists {} channels ({}); a person has one", kinds.len(), kinds.join(", ")),
                );
                continue;
            }
        }
        out.insert(name.clone(), HumanDecl { name: name.clone(), channel });
    }
    out
}

/// The one thing the file format requires of an `http` channel: an http(s) `url`. Its
/// other request options are the channel's to check when the agent is built.
fn http_url(node: &Node, path: &str, config: &Value, d: &mut Diags) -> bool {
    let at = node.get("url").unwrap_or(node);
    let problem = match config {
        Value::Object(o) => match o.get("url") {
            None => Some("`url` is required".to_string()),
            Some(Value::String(u)) if u.starts_with("http://") || u.starts_with("https://") => None,
            Some(Value::String(u)) => Some(format!("`{u}` is not an http(s) URL")),
            Some(_) => Some("`url` must be a string".to_string()),
        },
        _ => Some("expected a URL, or a mapping of request options with a `url`".to_string()),
    };
    match problem {
        Some(m) => {
            d.at(DiagCode::Parse, path, at, m);
            false
        }
        None => true,
    }
}

pub(crate) fn models(
    node: Option<&Node>,
    gateways: &mut IndexMap<String, GatewayDecl>,
    opts: &LoadOptions,
    d: &mut Diags,
) -> IndexMap<String, ModelDecl> {
    let mut out = IndexMap::new();
    let Some(node) = node else { return out };
    let Some(entries) = expect_map(node, "models", d) else { return out };
    for (alias, kspan, m) in entries {
        let path = join("models", alias);
        if !agenz_model::ids::is_ident(alias) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{alias}` is not a valid model alias"));
            continue;
        }
        if expect_map(m, &path, d).is_none() {
            continue;
        }
        known_keys(m, &path, &["gateway", "model", "params", "timeout", "retry", "fallback"], d);
        let Some(primary) = model_target(m, &path, gateways, opts, d) else { continue };
        let params = match m.get("params") {
            None => Map::new(),
            Some(p) => match resolve_config(p, &join(&path, "params"), opts, d) {
                Some(Value::Object(o)) => o,
                Some(_) => {
                    d.at(DiagCode::Parse, &join(&path, "params"), p, "`params` must be a mapping");
                    Map::new()
                }
                None => Map::new(),
            },
        };
        let timeout = get_dur(m, "timeout", &path, d);
        let retry = retry_policy(m, &path, RetryPolicy::default(), d);
        let mut fallback = vec![];
        if let Some(f) = m.get("fallback") {
            let fpath = join(&path, "fallback");
            match f.as_seq() {
                Some(items) => {
                    for (i, it) in items.iter().enumerate() {
                        let ipath = format!("{fpath}[{i}]");
                        if expect_map(it, &ipath, d).is_some() {
                            known_keys(it, &ipath, &["gateway", "model"], d);
                            if let Some(t) = model_target(it, &ipath, gateways, opts, d) {
                                fallback.push(t);
                            }
                        }
                    }
                }
                None => d.at(DiagCode::Parse, &fpath, f, "`fallback` must be a list of { gateway, model }"),
            }
        }
        out.insert(alias.clone(), ModelDecl { alias: alias.clone(), primary, params, timeout, retry, fallback });
    }
    out
}

// ---------------------------------------------------------------------------------
// limits, checkpoints, requires

pub(crate) fn limits(node: Option<&Node>, d: &mut Diags) -> Limits {
    let mut l = Limits::default();
    let Some(node) = node else { return l };
    if expect_map(node, "limits", d).is_none() {
        return l;
    }
    known_keys(node, "limits", &["max_steps", "on_limit", "timeout", "on_timeout"], d);
    if let Some(n) = get_u32(node, "max_steps", "limits", d) {
        if n == 0 {
            d.at(DiagCode::Parse, "limits.max_steps", node, "`max_steps` must be at least 1");
        } else {
            l.max_steps = n;
        }
    }
    if let Some(v) = node.get("on_limit")
        && let Some(x) = on_limit(v, "limits.on_limit", d)
    {
        l.on_limit = x;
    }
    if let Some(v) = node.get("on_timeout")
        && let Some(x) = on_limit(v, "limits.on_timeout", d)
    {
        l.on_timeout = x;
    }
    if let Some(t) = node.get("timeout") {
        let tpath = "limits.timeout";
        match &t.kind {
            NodeKind::Map(_) => {
                known_keys(t, tpath, &["run", "step", "wall"], d);
                if let Some(x) = get_dur(t, "run", tpath, d) {
                    l.run = x;
                }
                if let Some(x) = get_dur(t, "step", tpath, d) {
                    l.step = x;
                }
                if let Some(x) = get_dur(t, "wall", tpath, d) {
                    l.wall = x;
                }
            }
            _ => d.at(DiagCode::Parse, tpath, t, "`timeout` must be a mapping with run, step and wall"),
        }
    }
    l
}

pub(crate) fn checkpoints(node: Option<&Node>, opts: &LoadOptions, d: &mut Diags) -> Option<CheckpointConfig> {
    let node = node?;
    expect_map(node, "checkpoints", d)?;
    known_keys(node, "checkpoints", &["store", "path", "retention"], d);
    let store = match get_str(node, "store", "checkpoints", d).as_deref() {
        None | Some("memory") => StoreKind::Memory,
        Some("sqlite") => StoreKind::Sqlite,
        Some("host") => StoreKind::Host,
        Some(other) => {
            d.at(
                DiagCode::Parse,
                "checkpoints.store",
                node.get("store").unwrap_or(node),
                format!("unknown store `{other}` (expected memory, sqlite or host)"),
            );
            StoreKind::Memory
        }
    };
    let path = match node.get("path") {
        None => None,
        Some(p) => match resolve_config(p, "checkpoints.path", opts, d) {
            Some(Value::String(s)) => Some(s),
            Some(Value::Null) | None => None,
            Some(_) => {
                d.at(DiagCode::Parse, "checkpoints.path", p, "`path` must be a string");
                None
            }
        },
    };
    if path.is_some() && store != StoreKind::Sqlite {
        d.at(DiagCode::Parse, "checkpoints.path", node, "`path` is only used with `store: sqlite`");
    }
    let retention = get_dur(node, "retention", "checkpoints", d);
    Some(CheckpointConfig { store, path, retention })
}

pub(crate) fn requires(node: Option<&Node>, r: &Resolver, d: &mut Diags) -> IndexMap<String, ToolContract> {
    let mut out = IndexMap::new();
    let Some(node) = node else { return out };
    if expect_map(node, "requires", d).is_none() {
        return out;
    }
    known_keys(node, "requires", &["tools"], d);
    let Some(tools) = node.get("tools") else { return out };
    let Some(entries) = expect_map(tools, "requires.tools", d) else { return out };
    for (name, kspan, t) in entries {
        let path = join("requires.tools", name);
        if !agenz_model::ids::is_ident(name) && !agenz_model::ids::is_agent_name(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid tool name"));
            continue;
        }
        if expect_map(t, &path, d).is_none() {
            continue;
        }
        known_keys(t, &path, &["description", "input", "output", "side_effects"], d);
        let description = get_str(t, "description", &path, d);
        let input = match t.get("input") {
            Some(n) => value_type(n, &join(&path, "input"), r, d),
            None => {
                d.at(DiagCode::Parse, &path, t, "`input` is required (use `{}` for no input)");
                None
            }
        };
        let output = match t.get("output") {
            Some(n) => value_type(n, &join(&path, "output"), r, d),
            None => Some(Ty::Json),
        };
        let side_effects = get_bool(t, "side_effects", &path, d).unwrap_or(false);
        if let (Some(input), Some(output)) = (input, output) {
            out.insert(name.clone(), ToolContract { name: name.clone(), description, input, output, side_effects });
        }
    }
    out
}

/// A `prompts:` directory: its `.md` files by name.
pub(crate) struct PromptDir {
    /// The directory as written, for messages.
    pub dir: String,
    pub span: agenz_model::Span,
    pub files: IndexMap<String, String>,
}

/// One prompt read from a `prompts:` directory.
#[derive(Clone)]
pub(crate) struct PromptFile {
    /// `<dir>/<file>`, for messages.
    pub shown: String,
    pub text: String,
}

impl PromptDir {
    pub fn file(&self, name: &str) -> Option<PromptFile> {
        let text = self.files.get(name)?;
        Some(PromptFile { shown: format!("{}/{name}", self.dir.trim_end_matches('/')), text: text.clone() })
    }
}

/// `prompts: <dir>`: `<step>.md` is an `llm` step's prompt and `<step>.system.md` its
/// system prompt, relative to the agent file.
pub(crate) fn prompts(root: &Node, opts: &LoadOptions, d: &mut Diags) -> Option<PromptDir> {
    let node = root.get("prompts")?;
    let dir = get_str(root, "prompts", "", d)?;
    if dir.trim().is_empty() {
        d.at(DiagCode::Parse, "prompts", node, "`prompts` is empty: name a directory of `<step>.md` files");
        return None;
    }
    let Some(read) = opts.prompts else {
        d.at(DiagCode::Parse, "prompts", node, "`prompts:` needs the agent's files: load the agent from a file");
        return None;
    };
    match read(&dir) {
        Ok(files) => Some(PromptDir { dir, span: node.span, files: files.into_iter().collect() }),
        Err(e) => {
            d.at(DiagCode::Parse, "prompts", node, e);
            None
        }
    }
}
