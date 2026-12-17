//! Evaluation scopes: what `$name` references resolve to while a step runs.

use std::borrow::Cow;

use agenz_expr::{Compiled, Scope};
use agenz_model::{EvalError, FieldType, ValueExpr};
use indexmap::IndexMap;
use serde_json::{Map, Value};

/// A read-only view of a run for expressions and templates.
pub(crate) struct RunScope<'a> {
    pub state: &'a IndexMap<String, Value>,
    pub fields: &'a IndexMap<String, FieldType>,
    pub input: &'a Value,
    pub run_id: String,
    pub steps: u32,
    pub caller: Option<String>,
    pub visits: &'a IndexMap<String, u32>,
    pub env: &'a (dyn Fn(&str) -> Option<String> + Send + Sync),
    pub locals: &'a IndexMap<String, Value>,
}

impl Scope for RunScope<'_> {
    fn field(&self, name: &str) -> Option<Cow<'_, Value>> {
        match self.state.get(name) {
            Some(v) => Some(Cow::Borrowed(v)),
            None => match self.fields.get(name) {
                Some(f) if f.reads_optional() => Some(Cow::Owned(Value::Null)),
                _ => None,
            },
        }
    }
    fn input(&self) -> &Value {
        self.input
    }
    fn run_id(&self) -> String {
        self.run_id.clone()
    }
    fn steps(&self) -> u32 {
        self.steps
    }
    fn caller(&self) -> Option<String> {
        self.caller.clone()
    }
    fn visits(&self, step: &str) -> u32 {
        self.visits.get(step).copied().unwrap_or(0)
    }
    fn all_visits(&self) -> Map<String, Value> {
        self.visits.iter().map(|(k, v)| (k.clone(), Value::from(*v))).collect()
    }
    fn env(&self, name: &str) -> Option<String> {
        (self.env)(name)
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
