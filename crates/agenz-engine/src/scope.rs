//! Evaluation scopes: what `$name` references resolve to for one thread's step.

use std::borrow::Cow;

use agenz_expr::{Compiled, Scope};
use agenz_model::{EvalError, Meta, ValueExpr};
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::shared::Shared;

/// A read-only view of a run as one thread sees it.
pub(crate) struct ThreadScope<'a> {
    pub sh: &'a Shared,
    /// What the step receives: `$input`.
    pub input: &'a Value,
    /// The thread's state: the main state, or a branch's snapshot plus its writes.
    pub state: &'a IndexMap<String, Value>,
    /// Fields that read as null for this step (`wait: first`).
    pub masked: &'a [String],
    pub runs: &'a IndexMap<String, u32>,
    pub steps: u32,
    /// `_` in checks, inline-ask placeholders, a confirmation's tool input fields.
    pub locals: &'a IndexMap<String, Value>,
    /// `_meta` of the fields in `state`.
    pub metas: &'a IndexMap<String, Meta>,
    /// `_meta` of `input`.
    pub input_meta: &'a Meta,
    /// `$output`: the step's result and its `_meta`, once the action is done.
    pub output: Option<(&'a Value, Meta)>,
}

impl ThreadScope<'_> {
    /// The `_meta` of what a root names: a written field's own, confidence 1 for a value
    /// with none (the run's text, app facts, a run saved before 0.5), 0 for nothing.
    pub fn meta_of(&self, root: &str) -> Meta {
        match root {
            "input" => self.input_meta.clone(),
            "output" => self.output.as_ref().map(|(_, m)| m.clone()).unwrap_or_else(Meta::certain),
            "run.input" | "context" => Meta::certain(),
            f if self.masked.iter().any(|m| m == f) => Meta::empty(),
            f => match (self.metas.get(f), self.state.get(f)) {
                (Some(m), _) => m.clone(),
                (None, Some(v)) if !v.is_null() => Meta::certain(),
                _ => Meta::empty(),
            },
        }
    }

    /// Whether a root holds a value now: only those count toward a step's confidence.
    pub fn present(&self, root: &str) -> bool {
        match root {
            "input" => !self.input.is_null(),
            "run.input" | "context" => true,
            f if self.masked.iter().any(|m| m == f) => false,
            f => self.state.get(f).is_some_and(|v| !v.is_null()),
        }
    }
}

impl Scope for ThreadScope<'_> {
    /// A missing field reads as null (`07-execution.md`, "Run input and scope").
    fn field(&self, name: &str) -> Option<Cow<'_, Value>> {
        if self.masked.iter().any(|m| m == name) {
            return Some(Cow::Owned(Value::Null));
        }
        match self.state.get(name) {
            Some(v) => Some(Cow::Borrowed(v)),
            None if self.sh.inner.program.state.contains_key(name) => Some(Cow::Owned(Value::Null)),
            None => None,
        }
    }
    fn input(&self) -> &Value {
        self.input
    }
    fn run_input(&self) -> &Value {
        &self.sh.input
    }
    fn context(&self) -> &Value {
        &self.sh.context
    }
    fn run_id(&self) -> String {
        self.sh.run_id.to_string()
    }
    fn steps(&self) -> u32 {
        self.steps
    }
    fn runs(&self, step: &str) -> u32 {
        self.runs.get(step).copied().unwrap_or(0)
    }
    fn all_runs(&self) -> Map<String, Value> {
        self.runs.iter().map(|(k, v)| (k.clone(), Value::from(*v))).collect()
    }
    fn env(&self, name: &str) -> Option<String> {
        (self.sh.inner.opts.env)(name)
    }
    fn local(&self, name: &str) -> Option<Cow<'_, Value>> {
        match self.locals.get(name) {
            Some(v) => Some(Cow::Borrowed(v)),
            None if name == "output" => self.output.as_ref().map(|(v, _)| Cow::Borrowed(*v)),
            None => None,
        }
    }
    fn meta(&self, root: &str) -> Value {
        self.meta_of(root).to_value()
    }
}

/// Evaluate a value position.
pub(crate) fn eval_value(c: &Compiled, v: &ValueExpr, scope: &dyn Scope) -> Result<Value, EvalError> {
    Ok(match v {
        ValueExpr::Literal { value } => value.clone(),
        ValueExpr::Expr(e) => c.eval(e.id, scope)?,
        ValueExpr::Template(t) => Value::String(c.render(t.id, scope)?),
        ValueExpr::Object { fields } => {
            let mut m = Map::new();
            for (k, f) in fields {
                m.insert(k.clone(), eval_value(c, f, scope)?);
            }
            Value::Object(m)
        }
        ValueExpr::Array { items } => {
            Value::Array(items.iter().map(|i| eval_value(c, i, scope)).collect::<Result<_, _>>()?)
        }
    })
}

/// Evaluate a value position where a missing value reads as null (`match:`, `check:`).
pub(crate) fn eval_or_null(c: &Compiled, v: &ValueExpr, scope: &dyn Scope) -> Result<Value, EvalError> {
    match eval_value(c, v, scope) {
        Err(EvalError::Missing(_)) => Ok(Value::Null),
        r => r,
    }
}
