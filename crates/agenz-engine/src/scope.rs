//! Evaluation scopes: what `$name` references resolve to for one thread's step.

use std::borrow::Cow;

use agenz_expr::{Compiled, Scope};
use agenz_model::{EvalError, ValueExpr};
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
        self.locals.get(name).map(Cow::Borrowed)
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
