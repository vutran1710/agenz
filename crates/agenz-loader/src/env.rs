//! `$env` in config values (gateways, tools, people's channels, checkpoint paths).
//!
//! A value that is exactly `$env.X` is replaced by the variable; a missing one is a load
//! error. Inside a string, `{{ $env.X }}` is rendered. Other `$` expressions over `$env`
//! (`$env.X ?? "default"`) are evaluated. Nothing but `$env` can be read.

use std::borrow::Cow;

use agenz_expr::{Compiler, Scope, TypeEnv};
use agenz_model::{DiagCode, Ty, TypeTable};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};

use crate::LoadOptions;
use crate::diags::{Diags, join};
use crate::yaml::{Node, NodeKind};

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
    fn run_input(&self) -> &Value {
        &self.null
    }
    fn context(&self) -> &Value {
        &self.null
    }
    fn run_id(&self) -> String {
        String::new()
    }
    fn steps(&self) -> u32 {
        0
    }
    fn runs(&self, _: &str) -> u32 {
        0
    }
    fn all_runs(&self) -> Map<String, Value> {
        Map::new()
    }
    fn env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }
    fn local(&self, _: &str) -> Option<Cow<'_, Value>> {
        None
    }
}

/// `$env.NAME` written as the whole value: the variable's name.
pub(crate) fn env_ref(s: &str) -> Option<&str> {
    let name = s.trim().strip_prefix("$env.")?;
    agenz_model::ids::is_ident(name).then_some(name)
}

/// Resolve a config value. Returns `None` after reporting a problem.
pub(crate) fn resolve(node: &Node, path: &str, opts: &LoadOptions, d: &mut Diags) -> Option<Value> {
    match &node.kind {
        NodeKind::Str(s) => {
            if let Some(name) = env_ref(s) {
                return match (opts.env)(name) {
                    Some(v) => Some(Value::String(v)),
                    None if !opts.strict_env => Some(Value::Null),
                    None => {
                        d.at(DiagCode::UnknownName, path, node, format!("environment variable `{name}` is not set"));
                        None
                    }
                };
            }
            let is_tmpl = agenz_expr::template::is_template(s);
            let is_expr = !is_tmpl && agenz_expr::is_expression_text(s);
            if !is_expr && !is_tmpl {
                return Some(Value::String(agenz_expr::unescape_literal(s)));
            }
            let types = TypeTable::default();
            let empty: IndexMap<String, Ty> = IndexMap::new();
            let steps: IndexSet<String> = IndexSet::new();
            let env = TypeEnv::new(&types, &empty, &steps);
            let mut c = Compiler::new();
            let scope = EnvScope { env: opts.env, null: Value::Null };
            let only_env = |d: &mut Diags, e: &agenz_expr::ExprDiag| {
                if e.kind == agenz_expr::DiagKind::UnknownField {
                    d.at(DiagCode::UnknownName, path, node, "config values can only read `$env.NAME`");
                } else {
                    d.expr(path, node, s, e);
                }
            };
            let result = if is_tmpl {
                match c.template(s, &env) {
                    Ok(id) => c.finish().render(id, &scope).map(Value::String),
                    Err(e) => {
                        only_env(d, &e);
                        return None;
                    }
                }
            } else {
                match c.expr(s, &env) {
                    Ok((id, _)) => c.finish().eval(id, &scope),
                    Err(e) => {
                        only_env(d, &e);
                        return None;
                    }
                }
            };
            match result {
                Ok(v) => Some(v),
                Err(_) if !opts.strict_env => Some(Value::Null),
                Err(e) => {
                    d.at(DiagCode::UnknownName, path, node, e.to_string());
                    None
                }
            }
        }
        NodeKind::Map(entries) => {
            let mut m = Map::new();
            let mut ok = true;
            for (k, _, v) in entries {
                match resolve(v, &join(path, k), opts, d) {
                    Some(Value::Null) => {}
                    Some(x) => {
                        m.insert(k.clone(), x);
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
                match resolve(v, &format!("{path}[{i}]"), opts, d) {
                    Some(x) => out.push(x),
                    None => ok = false,
                }
            }
            ok.then_some(Value::Array(out))
        }
        _ => Some(node.to_json()),
    }
}
