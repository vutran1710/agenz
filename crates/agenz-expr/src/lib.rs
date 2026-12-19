//! Agenz expressions and templates.
//!
//! * Expressions are a type-checked subset of CEL in which `$name` references state
//!   fields, `$input`, `$context`, `$run`, `$env` and local bindings. They are parsed
//!   and checked once at load ([`Compiler::expr`]) and evaluated by a small tree-walking
//!   interpreter over JSON values ([`Compiled::eval`]). The interpreter has no I/O and
//!   cannot call anything but the built-in functions listed in the design docs.
//!   Plain-word `not`, `and`, `or` work alongside `!`, `&&`, `||`. An unset field and a
//!   `$context` key the app did not pass read as null, and null is false in a
//!   condition. Reading a key a value does not have, or any key of null, is an
//!   [`EvalError::Missing`] naming the path (D-68); `has()`, `first_of()` and `??`
//!   never fail on one, and a choice that was not picked (`$refund.partial`) reads as
//!   null (`false` for a choice without fields).
//! * Inline asks, `ask.<person>("question", choices, ...)`, are cut out of expression
//!   text first ([`ask::extract_asks`]).
//! * Templates are minijinja with the same `$name` references ([`Compiler::template`]).
//!   Null renders as empty text and non-text values as compact JSON. A missing path is
//!   false in `{% if %}`, skipped by `has()`/`first_of()`, and an error when printed
//!   or filtered.
//!   Extra functions `size`, `has`, `first_of`; extra filters `truncate`, `json`,
//!   `yaml`, `bullet`.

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

/// D-5: whether a string in a value position is an expression: it contains an
/// `ask.<person>(` call, or a `$` reference outside `{{ }}`. (Otherwise a string with `{{` is a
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
    /// Reference paths as written, without `$` (`invoice.amount`), to name a missing
    /// one in an error.
    paths: Vec<String>,
    /// Paths that are a choice of a `one of` value (`refund.partial`): empty, not
    /// missing, when another choice was picked.
    choices: Vec<String>,
    /// `$context` keys read: a key the app did not pass reads as null.
    context_keys: Vec<String>,
    /// `$x._meta` reads: the variable standing for it and the root whose metadata it is.
    metas: Vec<(String, String)>,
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

/// Names a template may use without `$`: minijinja's own and Agenz's functions.
const JINJA_GLOBALS: &[&str] = &[
    "range",
    "dict",
    "namespace",
    "debug",
    "loop",
    "self",
    "super",
    "caller",
    "varargs",
    "kwargs",
    "size",
    "has",
    "first_of",
    "true",
    "false",
    "none",
    "True",
    "False",
    "None",
];

impl Compiler {
    pub fn new() -> Self {
        Compiler { exprs: vec![], templates: vec![], env: jinja_env() }
    }

    /// Parse and type-check an expression (already free of inline asks).
    pub fn expr(&mut self, src: &str, env: &TypeEnv) -> Result<(ExprId, Ty), ExprDiag> {
        let mut ast = parser::parse(src)?;
        let ty = check::Checker::new(env).check(&mut ast)?;
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(CheckedExpr { ast, ty: ty.clone() });
        Ok((id, ty))
    }

    /// Compile a template and check its references. `{% include %}` must already be
    /// expanded (the loader does it from the prompts folder).
    pub fn template(&mut self, src: &str, env: &TypeEnv) -> Result<TemplateId, ExprDiag> {
        let mut rewritten = template::rewrite(src);
        let name = format!("t{}", self.templates.len());
        let paths = {
            let mut probe = minijinja::Environment::new();
            probe
                .add_template_owned(name.clone(), rewritten.clone())
                .map_err(|e| ExprDiag::new(format!("template: {}", jinja_msg(&e)), 0, src.len()))?;
            let tmpl = probe.get_template(&name).map_err(|e| ExprDiag::new(jinja_msg(&e), 0, src.len()))?;
            let mut paths: Vec<String> = tmpl.undeclared_variables(true).into_iter().collect();
            paths.sort();
            paths
        };
        let mut roots = IndexSet::new();
        let mut env_vars = IndexSet::new();
        let mut context_keys = IndexSet::new();
        // Paths ending in a choice without fields (`$refund.approve`), rendered as a
        // comparison with the picked choice.
        let mut unit_choices: Vec<(String, String, String)> = vec![];
        // Paths through a choice with fields (`$refund.partial.amount`): the choice
        // reads as its fields when picked and as empty otherwise.
        let mut payload_choices: IndexSet<(String, String, String)> = IndexSet::new();
        let mut shown_paths = vec![];
        // `$x…._meta` paths: (the text up to `._meta`, rewritten; the variable; the root).
        let mut metas: IndexSet<(String, String, String)> = IndexSet::new();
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
            if let Kind::Variant { unit: true, name, .. } = &ast.kind {
                let full = format!("__{}", &p[2..]);
                let parent = full[..full.len() - name.len() - 1].to_string();
                unit_choices.push((full, parent, name.clone()));
            }
            ast.walk(&mut |n| {
                if let Kind::Select(inner, f) = &n.kind
                    && f == "_meta"
                    && let Some(root) = eval::meta_root(inner)
                {
                    let var = format!("__meta__{}", root.replace('.', "__"));
                    metas.insert((format!("__{}", &eval::path_text(n)[1..]), var, root));
                }
                if let Kind::Variant { unit: false, of, name } = &n.kind {
                    let at = |e: &Expr| format!("__{}", &eval::path_text(e)[1..]);
                    payload_choices.insert((at(n), at(of.as_ref()), name.clone()));
                }
            });
            if r == "env"
                && let Some(v) = rest.first()
            {
                env_vars.insert(v.to_string());
            }
            if r == "context"
                && let Some(k) = rest.first()
            {
                context_keys.insert(k.to_string());
            }
            shown_paths.push(text[1..].to_string());
            roots.insert(r.to_string());
        }
        let mut by_len: Vec<_> = metas.iter().collect();
        by_len.sort_by_key(|(full, _, _)| std::cmp::Reverse(full.len()));
        for (full, var, _) in &by_len {
            rewritten = template::replace_path_prefix(&rewritten, full, var);
        }
        for (full, parent, choice) in &unit_choices {
            rewritten = template::replace_path(&rewritten, full, &format!("({parent} == {choice:?})"));
        }
        let mut payload: Vec<_> = payload_choices.iter().collect();
        payload.sort_by_key(|(full, _, _)| std::cmp::Reverse(full.len()));
        for (full, parent, choice) in &payload {
            rewritten = template::replace_path_prefix(&rewritten, full, &format!("__choice({parent}, {choice:?})"));
        }
        self.env
            .add_template_owned(name.clone(), rewritten)
            .map_err(|e| ExprDiag::new(format!("template: {}", jinja_msg(&e)), 0, src.len()))?;
        let id = TemplateId(self.templates.len() as u32);
        self.templates.push(TemplateInfo {
            name,
            roots: roots.into_iter().collect(),
            env_vars: env_vars.into_iter().collect(),
            paths: shown_paths,
            choices: payload_choices.into_iter().map(|(full, _, _)| full[2..].to_string()).collect(),
            context_keys: context_keys.into_iter().collect(),
            metas: metas.into_iter().map(|(_, var, root)| (var, root)).collect(),
        });
        Ok(id)
    }

    /// The root references (without `$`) of an expression compiled so far.
    pub fn expr_roots(&self, id: ExprId) -> IndexSet<String> {
        self.exprs.get(id.0 as usize).map(|e| expr_roots(&e.ast)).unwrap_or_default()
    }

    /// The root references (without `$`) of a template compiled so far.
    pub fn template_roots(&self, id: TemplateId) -> &[String] {
        self.templates.get(id.0 as usize).map(|t| t.roots.as_slice()).unwrap_or(&[])
    }

    /// The `$env.X` variables a template compiled so far reads.
    pub fn template_env_vars(&self, id: TemplateId) -> &[String] {
        self.templates.get(id.0 as usize).map(|t| t.env_vars.as_slice()).unwrap_or(&[])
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

/// The error detail of printing a missing path; `render` replaces it with the path.
const MISSING: &str = "a missing value was printed";

/// The first path of a template that does not resolve in `ctx`, as an error naming it.
fn missing_path(ctx: &BTreeMap<String, Value>, t: &TemplateInfo) -> Option<EvalError> {
    for p in &t.paths {
        let mut segs = p.split('.');
        let root = segs.next().unwrap_or_default();
        if root == "env" {
            continue;
        }
        let Some(mut cur) = ctx.get(&format!("__{root}")) else { continue };
        let mut at = format!("${root}");
        for seg in segs {
            let here = format!("{}.{seg}", &at[1..]);
            if t.choices.contains(&here) {
                // A choice reads as its fields when picked: `{"partial": {...}}`.
                match cur {
                    Value::Object(o) if o.len() == 1 && o.contains_key(seg) => cur = &o[seg],
                    Value::String(s) if s == seg => break,
                    _ => {
                        if p.len() > here.len() {
                            return Some(EvalError::Missing(format!("`${p}`: `{here}` was not picked")));
                        }
                        break;
                    }
                }
            } else {
                match cur {
                    Value::Object(o) if o.contains_key(seg) => cur = &o[seg],
                    other => return Some(eval::missing_key(&at, seg, Some(other)).with_path(p)),
                }
            }
            at = format!("${here}");
        }
    }
    None
}

trait WithPath {
    fn with_path(self, full: &str) -> EvalError;
}

impl WithPath for EvalError {
    /// Name the whole path read (`$a.b.c`), not only its first missing part.
    fn with_path(self, full: &str) -> EvalError {
        match self {
            EvalError::Missing(m) => match m.split_once("`: ") {
                Some((_, why)) => EvalError::Missing(format!("`${full}`: {why}")),
                None => EvalError::Missing(m),
            },
            other => other,
        }
    }
}

fn jinja_env() -> minijinja::Environment<'static> {
    use minijinja::value::{Rest, Value as JValue};
    use minijinja::{Error, ErrorKind, UndefinedBehavior};
    let mut env = minijinja::Environment::new();
    // D-68: a missing path is false in `{% if %}`, skipped by `has()` and `first_of()`,
    // and an error when printed or passed to a filter; null prints as empty text.
    env.set_undefined_behavior(UndefinedBehavior::Chainable);
    env.set_formatter(|out, _state, value| {
        let write = |out: &mut minijinja::Output, s: &str| {
            out.write_str(s).map_err(|_| Error::new(ErrorKind::WriteFailure, "write failed"))
        };
        if value.is_undefined() {
            return Err(Error::new(ErrorKind::UndefinedError, MISSING));
        }
        if value.is_none() {
            return Ok(());
        }
        if let Some(s) = value.as_str() {
            return write(out, s);
        }
        let text = serde_json::to_string(value).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
        write(out, &text)
    });
    let present = |v: &JValue| !v.is_undefined() && !v.is_none();
    let defined = |v: &JValue| -> Result<(), Error> {
        if v.is_undefined() { Err(Error::new(ErrorKind::UndefinedError, MISSING)) } else { Ok(()) }
    };
    env.add_function("size", move |v: JValue| -> Result<usize, Error> {
        defined(&v)?;
        if v.is_none() {
            return Ok(0);
        }
        if let Some(s) = v.as_str() {
            return Ok(s.chars().count());
        }
        v.len().ok_or_else(|| Error::new(ErrorKind::InvalidOperation, format!("size() of {}", v.kind())))
    });
    env.add_function("has", move |v: JValue| present(&v));
    env.add_function("first_of", move |args: Rest<JValue>| -> JValue {
        args.iter().find(|v| present(v)).cloned().unwrap_or(JValue::from(()))
    });
    // `$refund.partial` in a template: the choice's fields when picked, else null.
    env.add_function("__choice", |v: JValue, name: String| -> JValue {
        if v.as_str() == Some(name.as_str()) {
            return JValue::from(BTreeMap::<String, JValue>::new());
        }
        if v.len() == Some(1)
            && let Ok(inner) = v.get_attr(&name)
            && !inner.is_undefined()
        {
            return inner;
        }
        JValue::from(())
    });
    env.add_filter("truncate", move |v: JValue, n: usize| -> Result<String, Error> {
        defined(&v)?;
        let s = match v.as_str() {
            Some(s) => s.to_string(),
            None if v.is_none() => String::new(),
            None => serde_json::to_string(&v).unwrap_or_default(),
        };
        Ok(template::truncate(&s, n))
    });
    env.add_filter("json", move |v: JValue| -> Result<String, Error> {
        defined(&v)?;
        serde_json::to_string(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))
    });
    env.add_filter("yaml", move |v: JValue| -> Result<String, Error> {
        defined(&v)?;
        let j = serde_json::to_value(&v).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))?;
        Ok(template::to_yaml(&j))
    });
    env.add_filter("bullet", move |v: JValue| -> Result<String, Error> {
        defined(&v)?;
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

    /// The root references a template reads.
    pub fn template_roots(&self, id: TemplateId) -> &[String] {
        self.templates.get(id.0 as usize).map(|t| t.roots.as_slice()).unwrap_or(&[])
    }

    /// Evaluate an expression.
    pub fn eval(&self, id: ExprId, scope: &dyn Scope) -> Result<Value, EvalError> {
        let e = self.exprs.get(id.0 as usize).ok_or_else(|| EvalError::Type(format!("unknown expression {}", id.0)))?;
        let mut ev = eval::Evaluator::new(scope, &self.regexes);
        ev.eval(&e.ast).map(eval::V::into_value)
    }

    /// Render a template. Null renders as empty text; printing a missing path or a
    /// missing environment variable is an error.
    pub fn render(&self, id: TemplateId, scope: &dyn Scope) -> Result<String, EvalError> {
        let t = self
            .templates
            .get(id.0 as usize)
            .ok_or_else(|| EvalError::Template(format!("unknown template {}", id.0)))?;
        let mut ctx: BTreeMap<String, Value> = BTreeMap::new();
        for r in &t.roots {
            let v: Value = match r.as_str() {
                _ if scope.local(r).is_some() => scope.local(r).map(Cow::into_owned).unwrap_or(Value::Null),
                "input" => scope.input().clone(),
                "context" => scope.context().clone(),
                "run" => {
                    let mut m = Map::new();
                    m.insert("id".into(), Value::String(scope.run_id()));
                    m.insert("input".into(), scope.run_input().clone());
                    m.insert("steps".into(), Value::from(scope.steps()));
                    m.insert("runs".into(), Value::Object(scope.all_runs()));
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
                // A field nothing has written reads as null: false in `{% if %}` and
                // empty when printed.
                f => scope.field(f).map(Cow::into_owned).unwrap_or(Value::Null),
            };
            ctx.insert(format!("__{r}"), v);
        }
        for (var, root) in &t.metas {
            ctx.insert(var.clone(), scope.meta(root));
        }
        if let Some(Value::Object(c)) = ctx.get_mut("__context") {
            for k in &t.context_keys {
                c.entry(k.clone()).or_insert(Value::Null);
            }
        }
        let tmpl = self.env.get_template(&t.name).map_err(|e| EvalError::Template(jinja_msg(&e)))?;
        tmpl.render(minijinja::Value::from(minijinja::value::Serde(&ctx))).map_err(|e| {
            if e.kind() == minijinja::ErrorKind::UndefinedError
                && let Some(named) = missing_path(&ctx, t)
            {
                return named;
            }
            EvalError::Template(jinja_msg(&e))
        })
    }
}

#[cfg(test)]
mod tests;
