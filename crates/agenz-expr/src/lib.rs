//! Agenz expressions and templates.
//!
//! * Expressions are a type-checked subset of CEL in which `$name` references state
//!   fields, `$input`, `$run`, `$env` and branch-local bindings. They are parsed and
//!   checked once at load ([`Compiler::expr`]) and evaluated by a small tree-walking
//!   interpreter over JSON values ([`Compiled::eval`]). The interpreter has no I/O and
//!   cannot call anything but the built-in functions listed in the design docs.
//! * `ask(...)` calls are cut out of expression text first ([`ask::extract_asks`]).
//! * Templates are minijinja with the same `$name` references ([`Compiler::template`]).

pub mod ask;
pub mod ast;
mod check;
mod eval;
mod lexer;
pub mod parser;
pub mod template;
mod time;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use agenz_model::program::{ExprId, TemplateId};
use agenz_model::{EvalError, Ty};
use indexmap::IndexSet;
use serde_json::{Map, Value};

pub use check::{DiagKind, TypeEnv, ty_name};
pub use eval::Scope;
pub use time::{format_rfc3339, parse_rfc3339};

use crate::ast::{Expr, Kind};

/// A problem in an expression or template, with a byte span into its source.
#[derive(Clone, Debug, PartialEq)]
pub struct ExprDiag {
    pub message: String,
    pub start: usize,
    pub end: usize,
    pub kind: DiagKind,
}

impl ExprDiag {
    pub fn new(message: impl Into<String>, start: usize, end: usize) -> Self {
        ExprDiag { message: message.into(), start, end, kind: DiagKind::Syntax }
    }
    pub fn with_code(mut self, kind: DiagKind) -> Self {
        self.kind = kind;
        self
    }
}

impl fmt::Display for ExprDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Whether `s` looks like an identifier.
pub(crate) fn ids_like(s: &str) -> bool {
    agenz_model::ids::is_ident(s)
}

/// D-5: whether a string in a value position is an expression: it contains an `ask(` or `ask:name(`
/// call, or a `$` reference outside `{{ }}`. (Otherwise a string with `{{` is a
/// template, and anything else a literal.)
pub fn is_expression_text(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' && b.get(i + 1) == Some(&b'{') {
            match s[i + 2..].find("}}") {
                Some(end) => {
                    i += 2 + end + 2;
                    continue;
                }
                None => break,
            }
        }
        if b[i] == b'$'
            && (i == 0 || b[i - 1] != b'$')
            && b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        {
            return true;
        }
        i += 1;
    }
    ask::has_ask(s)
}

/// Unescape `$$` to `$` in a literal string.
pub fn unescape_literal(s: &str) -> String {
    s.replace("$$", "$")
}

/// Parse and type-check an expression without storing it.
pub fn check_expr(src: &str, env: &TypeEnv) -> Result<Ty, ExprDiag> {
    let mut e = parser::parse(src)?;
    check::Checker::new(env).check(&mut e)
}

/// Parse an expression (for tools that inspect references).
pub fn parse_expr(src: &str) -> Result<Expr, ExprDiag> {
    parser::parse(src)
}

/// The root references (`$name`, without `$`) an expression reads.
pub fn expr_roots(e: &Expr) -> IndexSet<String> {
    let mut out = IndexSet::new();
    e.walk(&mut |n| {
        if let Kind::Ref(r) = &n.kind {
            out.insert(r.clone());
        }
    });
    out
}

struct CheckedExpr {
    ast: Expr,
    ty: Ty,
}

struct TemplateInfo {
    name: String,
    /// Root references the template reads (without `$`).
    roots: Vec<String>,
    /// `$env.X` variables read.
    env_vars: Vec<String>,
    /// Roots that are sum values narrowed to a variant: rendered as their payload.
    payload_roots: Vec<String>,
}

/// Accumulates compiled expressions and templates of one program.
pub struct Compiler {
    exprs: Vec<CheckedExpr>,
    templates: Vec<TemplateInfo>,
    env: minijinja::Environment<'static>,
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

const JINJA_GLOBALS: &[&str] =
    &["range", "dict", "namespace", "debug", "loop", "self", "super", "caller", "varargs", "kwargs"];

impl Compiler {
    pub fn new() -> Self {
        Compiler { exprs: vec![], templates: vec![], env: jinja_env() }
    }

    /// Parse and type-check an expression (already free of `ask(...)`).
    pub fn expr(&mut self, src: &str, env: &TypeEnv) -> Result<(ExprId, Ty), ExprDiag> {
        let mut ast = parser::parse(src)?;
        let ty = check::Checker::new(env).check(&mut ast)?;
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(CheckedExpr { ast, ty: ty.clone() });
        Ok((id, ty))
    }

    /// Compile a template and check its references.
    pub fn template(&mut self, src: &str, env: &TypeEnv) -> Result<TemplateId, ExprDiag> {
        let rewritten = template::rewrite(src);
        let name = format!("t{}", self.templates.len());
        self.env
            .add_template_owned(name.clone(), rewritten)
            .map_err(|e| ExprDiag::new(format!("template: {}", jinja_msg(&e)), 0, src.len()))?;
        let tmpl = self.env.get_template(&name).map_err(|e| ExprDiag::new(jinja_msg(&e), 0, src.len()))?;
        let mut paths: Vec<String> = tmpl.undeclared_variables(true).into_iter().collect();
        paths.sort();
        let mut roots = IndexSet::new();
        let mut env_vars = IndexSet::new();
        let mut payload_roots = IndexSet::new();
        for p in paths {
            let mut segs = p.split('.');
            let root = segs.next().unwrap_or_default();
            let Some(r) = root.strip_prefix("__") else {
                if JINJA_GLOBALS.contains(&root) {
                    continue;
                }
                return Err(ExprDiag::new(
                    format!(
                        "unknown variable `{root}` in template (references start with `$`, e.g. `{{{{ ${root} }}}}`)"
                    ),
                    0,
                    src.len(),
                )
                .with_code(DiagKind::UnknownField));
            };
            // Type-check the access path as an expression: `$r.a.b`.
            let rest: Vec<&str> = segs.collect();
            let mut text = format!("${r}");
            for s in &rest {
                text.push('.');
                text.push_str(s);
            }
            let mut ast = parser::parse(&text).map_err(|e| ExprDiag { start: 0, end: src.len(), ..e })?;
            check::Checker::new(env).check(&mut ast).map_err(|e| ExprDiag {
                message: format!("in template: {}", e.message),
                start: 0,
                end: src.len(),
                kind: e.kind,
            })?;
            let mut has_payload = false;
            ast.walk(&mut |n| {
                if matches!(n.kind, Kind::PayloadSelect(..)) {
                    has_payload = true;
                }
            });
            if has_payload && !rest.is_empty() {
                payload_roots.insert(r.to_string());
            }
            if r == "env" {
                if let Some(v) = rest.first() {
                    env_vars.insert(v.to_string());
                }
            }
            roots.insert(r.to_string());
        }
        let id = TemplateId(self.templates.len() as u32);
        self.templates.push(TemplateInfo {
            name,
            roots: roots.into_iter().collect(),
            env_vars: env_vars.into_iter().collect(),
            payload_roots: payload_roots.into_iter().collect(),
        });
        Ok(id)
    }

    pub fn finish(self) -> Compiled {
        Compiled {
            exprs: self.exprs,
            templates: self.templates,
            env: Arc::new(self.env),
            regexes: eval::RegexCache::default(),
        }
    }
}

fn jinja_msg(e: &minijinja::Error) -> String {
    match e.detail() {
        Some(d) => format!("{} ({d})", e.kind()),
        None => e.to_string(),
    }
}

fn jinja_env() -> minijinja::Environment<'static> {
    use minijinja::{Error, ErrorKind, UndefinedBehavior};
    let mut env = minijinja::Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::SemiStrict);
    env.set_formatter(|out, _state, value| {
        if value.is_undefined() {
            return Err(Error::new(ErrorKind::UndefinedError, "undefined value"));
        }
        if let Some(s) = value.as_str() {
            out.write_str(s).map_err(|_| Error::new(ErrorKind::WriteFailure, "write failed"))?;
            return Ok(());
        }
        let text = serde_json::to_string(value).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
        out.write_str(&text).map_err(|_| Error::new(ErrorKind::WriteFailure, "write failed"))
    });
    env.add_filter("json", |v: minijinja::Value| -> Result<String, Error> {
        serde_json::to_string(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))
    });
    env.add_filter("yaml", |v: minijinja::Value| -> Result<String, Error> {
        let j = serde_json::to_value(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
        Ok(template::to_yaml(&j))
    });
    env.add_filter("bullet", |v: minijinja::Value| -> Result<String, Error> {
        let j = serde_json::to_value(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
        Ok(template::to_bullets(&j))
    });
    env
}

/// Compiled expressions and templates of one program.
pub struct Compiled {
    exprs: Vec<CheckedExpr>,
    templates: Vec<TemplateInfo>,
    env: Arc<minijinja::Environment<'static>>,
    regexes: eval::RegexCache,
}

impl fmt::Debug for Compiled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compiled").field("exprs", &self.exprs.len()).field("templates", &self.templates.len()).finish()
    }
}

impl Compiled {
    /// The static type of an expression.
    pub fn expr_ty(&self, id: ExprId) -> Option<&Ty> {
        self.exprs.get(id.0 as usize).map(|e| &e.ty)
    }

    /// The root references an expression reads.
    pub fn expr_roots(&self, id: ExprId) -> IndexSet<String> {
        self.exprs.get(id.0 as usize).map(|e| expr_roots(&e.ast)).unwrap_or_default()
    }

    /// Evaluate an expression.
    pub fn eval(&self, id: ExprId, scope: &dyn Scope) -> Result<Value, EvalError> {
        let e = self.exprs.get(id.0 as usize).ok_or_else(|| EvalError::Type(format!("unknown expression {}", id.0)))?;
        let mut ev = eval::Evaluator::new(scope, &self.regexes);
        ev.eval(&e.ast).map(eval::V::into_value)
    }

    /// Render a template.
    pub fn render(&self, id: TemplateId, scope: &dyn Scope) -> Result<String, EvalError> {
        let t = self
            .templates
            .get(id.0 as usize)
            .ok_or_else(|| EvalError::Template(format!("unknown template {}", id.0)))?;
        let mut ctx: BTreeMap<String, Value> = BTreeMap::new();
        // Unset state fields stay undefined, as in Jinja: `{% if $x %}` and
        // `$x is defined` work, while printing one fails (D-13 for templates).
        let mut unset: Vec<&str> = vec![];
        for r in &t.roots {
            let v: Value = match r.as_str() {
                _ if scope.local(r).is_some() => scope.local(r).map(Cow::into_owned).unwrap_or(Value::Null),
                "input" => scope.input().clone(),
                "run" => {
                    let mut m = Map::new();
                    m.insert("id".into(), Value::String(scope.run_id()));
                    m.insert("steps".into(), Value::from(scope.steps()));
                    m.insert("caller".into(), scope.caller().map(Value::String).unwrap_or(Value::Null));
                    m.insert("visits".into(), Value::Object(scope.all_visits()));
                    Value::Object(m)
                }
                "env" => {
                    let mut m = Map::new();
                    for name in &t.env_vars {
                        let v = scope
                            .env(name)
                            .ok_or_else(|| EvalError::Missing(format!("environment variable `{name}`")))?;
                        m.insert(name.clone(), Value::String(v));
                    }
                    Value::Object(m)
                }
                f => match scope.field(f) {
                    Some(v) => v.into_owned(),
                    None => {
                        unset.push(f);
                        continue;
                    }
                },
            };
            let v = if t.payload_roots.contains(r) {
                match v {
                    Value::Object(mut o) if o.len() == 1 => {
                        let k = o.keys().next().cloned().unwrap_or_default();
                        o.remove(&k).unwrap_or(Value::Null)
                    }
                    other => other,
                }
            } else {
                v
            };
            ctx.insert(format!("__{r}"), v);
        }
        let tmpl = self.env.get_template(&t.name).map_err(|e| EvalError::Template(jinja_msg(&e)))?;
        tmpl.render(minijinja::Value::from(minijinja::value::Serde(&ctx))).map_err(|e| {
            if e.kind() == minijinja::ErrorKind::UndefinedError && !unset.is_empty() {
                let names: Vec<String> = unset.iter().map(|f| format!("`${f}`")).collect();
                EvalError::Missing(format!("{} is not set", names.join(", ")))
            } else {
                EvalError::Template(jinja_msg(&e))
            }
        })
    }
}

#[cfg(test)]
mod tests;
