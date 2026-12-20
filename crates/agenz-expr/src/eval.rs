//! Evaluation over `serde_json::Value`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agenz_model::json::{json_eq, num_cmp};
use agenz_model::{Dur, EvalError};
use serde_json::{Map, Number, Value};

use crate::ast::{BinOp, Expr, Kind, MacroKind, UnOp};
use crate::time::{format_rfc3339, parse_rfc3339};

/// What an expression can read at run time.
pub trait Scope {
    /// A state field's current value. `None` when unset (and not optional — the scope
    /// returns `Some(null)` for unset optional fields).
    fn field(&self, name: &str) -> Option<Cow<'_, Value>>;
    /// `$input`: what the step received (the previous step's output; for the first
    /// step, what the user typed).
    fn input(&self) -> &Value;
    /// `$run.input`: what the user typed, as a JSON string.
    fn run_input(&self) -> &Value;
    /// `$context`: the app's facts, as a JSON object.
    fn context(&self) -> &Value;
    fn run_id(&self) -> String;
    /// Step runs so far (`$run.steps`).
    fn steps(&self) -> u32;
    /// Runs of one step (`$run.runs.<step>`).
    fn runs(&self, step: &str) -> u32;
    fn all_runs(&self) -> Map<String, Value>;
    fn env(&self, name: &str) -> Option<String>;
    /// Local bindings, by name without `$`: `_` in checks, inline-ask placeholders
    /// (`__ask0`), a confirmation's tool input fields.
    fn local(&self, name: &str) -> Option<Cow<'_, Value>>;
    /// `$x._meta`: the metadata of the value a reference's root names (a field,
    /// `input`, `run.input` or `context`). Confidence 1 unless the scope knows better.
    fn meta(&self, root: &str) -> Value {
        let _ = root;
        serde_json::json!({ "confidence": 1.0 })
    }
}

/// The root `$x._meta` reads: `run.input` and `context` by name, else the reference.
pub(crate) fn meta_root(e: &Expr) -> Option<String> {
    match &e.kind {
        Kind::Ref(r) => Some(r.clone()),
        Kind::Select(inner, f) => match &inner.kind {
            Kind::Ref(r) if r == "run" && f == "input" => Some("run.input".into()),
            Kind::Ref(r) if r == "context" => Some("context".into()),
            _ => meta_root(inner),
        },
        Kind::Variant { of, .. } => meta_root(of),
        Kind::Index(a, _) => meta_root(a),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(crate) enum V<'s> {
    J(Cow<'s, Value>),
    Dur(i64),
    Ts(i64),
}

impl<'s> V<'s> {
    fn owned(v: Value) -> Self {
        V::J(Cow::Owned(v))
    }
    pub(crate) fn into_value(self) -> Value {
        match self {
            V::J(c) => c.into_owned(),
            V::Dur(ms) => Value::String(Dur::from_millis(ms.max(0) as u64).to_string()),
            V::Ts(ms) => Value::String(format_rfc3339(ms)),
        }
    }
    fn json(&self) -> Option<&Value> {
        match self {
            V::J(c) => Some(c.as_ref()),
            _ => None,
        }
    }
    fn kind(&self) -> &'static str {
        match self {
            V::J(c) => agenz_model::json::kind_name(c),
            V::Dur(_) => "duration",
            V::Ts(_) => "timestamp",
        }
    }
}

fn type_err<T>(msg: impl Into<String>) -> Result<T, EvalError> {
    Err(EvalError::Type(msg.into()))
}

/// A small cache of compiled regexes.
#[derive(Default)]
pub(crate) struct RegexCache(Mutex<HashMap<String, Arc<regex::Regex>>>);

impl RegexCache {
    fn get(&self, pat: &str) -> Result<Arc<regex::Regex>, EvalError> {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(r) = m.get(pat) {
            return Ok(r.clone());
        }
        let r = Arc::new(
            regex::Regex::new(pat)
                .map_err(|e| EvalError::Function { name: "matches".into(), message: e.to_string() })?,
        );
        if m.len() > 256 {
            m.clear();
        }
        m.insert(pat.to_string(), r.clone());
        Ok(r)
    }
}

pub(crate) struct Evaluator<'s> {
    pub scope: &'s dyn Scope,
    pub regexes: &'s RegexCache,
    vars: Vec<(String, V<'s>)>,
}

impl<'s> Evaluator<'s> {
    pub fn new(scope: &'s dyn Scope, regexes: &'s RegexCache) -> Self {
        Evaluator { scope, regexes, vars: vec![] }
    }

    pub fn eval(&mut self, e: &'s Expr) -> Result<V<'s>, EvalError> {
        match &e.kind {
            Kind::Lit(v) => Ok(V::J(Cow::Borrowed(v))),
            Kind::Ref(name) => self.reference(name),
            Kind::Ident(name) => self
                .vars
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| EvalError::Missing(format!("variable `{name}`"))),
            Kind::Select(inner, field) if field == "_meta" => match meta_root(inner) {
                Some(root) if root == "output" || self.scope.local(&root).is_none() => {
                    Ok(V::owned(self.scope.meta(&root)))
                }
                _ => Ok(V::owned(serde_json::json!({ "confidence": 1.0 }))),
            },
            Kind::Select(inner, field) => {
                // `$env.X` and `$run.runs.X` without materializing the whole object.
                if let Kind::Ref(r) = &inner.kind
                    && r == "env"
                    && self.scope.local("env").is_none()
                {
                    // A missing variable reads as null, like a missing field.
                    return Ok(V::owned(self.scope.env(field).map(Value::String).unwrap_or(Value::Null)));
                }
                if let Kind::Select(i2, f2) = &inner.kind
                    && f2 == "runs"
                    && matches!(&i2.kind, Kind::Ref(r) if r == "run")
                    && self.scope.local("run").is_none()
                {
                    return Ok(V::owned(Value::from(self.scope.runs(field))));
                }
                // A key the app did not pass reads as null: `$context.email`.
                if let Kind::Ref(r) = &inner.kind
                    && r == "context"
                    && self.scope.local("context").is_none()
                    && let Value::Object(o) = self.scope.context()
                {
                    return Ok(o.get(field).map(|x| V::J(Cow::Borrowed(x))).unwrap_or_else(|| V::owned(Value::Null)));
                }
                let v = self.eval(inner)?;
                select(v, field, inner)
            }
            Kind::Variant { of, name, unit } => {
                let v = self.eval(of)?;
                Ok(variant(v, name, *unit))
            }
            Kind::Index(a, i) => {
                let av = self.eval(a)?;
                let iv = self.eval(i)?;
                index(av, iv, a)
            }
            Kind::Call(name, args) => self.call(name, args),
            Kind::Method(t, name, args) => {
                let tv = self.eval(t)?;
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                self.method(tv, name, vals)
            }
            Kind::Unary(op, a) => {
                let v = self.eval(a)?;
                match op {
                    UnOp::Not => Ok(V::owned(Value::Bool(!truthy(&v)?))),
                    UnOp::Neg => match v {
                        V::Dur(d) => Ok(V::Dur(-d)),
                        V::J(c) => match c.as_ref() {
                            Value::Number(n) => {
                                if let Some(i) = n.as_i64() {
                                    i.checked_neg().map(|x| V::owned(Value::from(x))).ok_or(EvalError::Overflow)
                                } else {
                                    num_value(-n.as_f64().unwrap_or(0.0))
                                }
                            }
                            other => type_err(format!("cannot negate {}", agenz_model::json::kind_name(other))),
                        },
                        V::Ts(_) => type_err("cannot negate a timestamp"),
                    },
                }
            }
            Kind::Binary(op, a, b) => {
                let av = self.eval(a)?;
                let bv = self.eval(b)?;
                binary(*op, av, bv)
            }
            Kind::And(a, b) => {
                // CEL error absorption: `false && error` and `error && false` are false.
                match self.eval(a).and_then(|v| truthy(&v)) {
                    Ok(false) => Ok(V::owned(Value::Bool(false))),
                    Ok(true) => Ok(V::owned(Value::Bool(self.eval(b).and_then(|v| truthy(&v))?))),
                    Err(e1) => match self.eval(b).and_then(|v| truthy(&v)) {
                        Ok(false) => Ok(V::owned(Value::Bool(false))),
                        _ => Err(e1),
                    },
                }
            }
            Kind::Or(a, b) => match self.eval(a).and_then(|v| truthy(&v)) {
                Ok(true) => Ok(V::owned(Value::Bool(true))),
                Ok(false) => Ok(V::owned(Value::Bool(self.eval(b).and_then(|v| truthy(&v))?))),
                Err(e1) => match self.eval(b).and_then(|v| truthy(&v)) {
                    Ok(true) => Ok(V::owned(Value::Bool(true))),
                    _ => Err(e1),
                },
            },
            Kind::Coalesce(a, b) => match self.eval(a) {
                Ok(V::J(c)) if c.is_null() => self.eval(b),
                Ok(v) => Ok(v),
                Err(EvalError::Missing(_)) => self.eval(b),
                Err(e) => Err(e),
            },
            Kind::Cond(c, a, b) => {
                let cv = self.eval(c)?;
                if truthy(&cv)? { self.eval(a) } else { self.eval(b) }
            }
            Kind::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.eval(it)?.into_value());
                }
                Ok(V::owned(Value::Array(out)))
            }
            Kind::Map(entries) => {
                let mut out = Map::new();
                for (k, v) in entries {
                    let kv = self.eval(k)?.into_value();
                    let Value::String(ks) = kv else {
                        return type_err("map keys must be strings");
                    };
                    let vv = self.eval(v)?.into_value();
                    out.insert(ks, vv);
                }
                Ok(V::owned(Value::Object(out)))
            }
            Kind::Macro { kind, target, var, a, b } => self.macro_(*kind, target, var, a, b.as_deref()),
        }
    }

    fn reference(&mut self, name: &str) -> Result<V<'s>, EvalError> {
        if let Some(v) = self.scope.local(name) {
            return Ok(V::J(v));
        }
        match name {
            "input" => Ok(V::J(Cow::Borrowed(self.scope.input()))),
            "context" => Ok(V::J(Cow::Borrowed(self.scope.context()))),
            "run" => {
                let mut m = Map::new();
                m.insert("id".into(), Value::String(self.scope.run_id()));
                m.insert("input".into(), self.scope.run_input().clone());
                m.insert("steps".into(), Value::from(self.scope.steps()));
                m.insert("runs".into(), Value::Object(self.scope.all_runs()));
                Ok(V::owned(Value::Object(m)))
            }
            "env" => Err(EvalError::Missing("`$env` can only be read one variable at a time: `$env.NAME`".into())),
            // A field nothing has written yet reads as null.
            n => Ok(self.scope.field(n).map(V::J).unwrap_or_else(|| V::owned(Value::Null))),
        }
    }

    fn macro_(
        &mut self,
        kind: MacroKind,
        target: &'s Expr,
        var: &str,
        a: &'s Expr,
        b: Option<&'s Expr>,
    ) -> Result<V<'s>, EvalError> {
        let tv = self.eval(target)?;
        let items: Vec<V<'s>> = match tv {
            V::J(Cow::Borrowed(Value::Array(arr))) => arr.iter().map(|x| V::J(Cow::Borrowed(x))).collect(),
            V::J(Cow::Owned(Value::Array(arr))) => arr.into_iter().map(V::owned).collect(),
            V::J(Cow::Borrowed(Value::Object(o))) => o.keys().map(|k| V::owned(Value::String(k.clone()))).collect(),
            V::J(Cow::Owned(Value::Object(o))) => o.into_iter().map(|(k, _)| V::owned(Value::String(k))).collect(),
            other => return type_err(format!("`{kind:?}` needs a list or map, found {}", other.kind())),
        };
        let mut count = 0usize;
        let mut out = vec![];
        let mut err: Option<EvalError> = None;
        let mut all = true;
        let mut any = false;
        for it in items {
            self.vars.push((var.to_string(), it.clone()));
            let r = self.eval(a);
            let step: Result<(), EvalError> = (|| {
                match kind {
                    MacroKind::All => match r.and_then(|v| truthy(&v)) {
                        Ok(false) => all = false,
                        Ok(true) => {}
                        Err(e) => err = err.take().or(Some(e)),
                    },
                    MacroKind::Exists => match r.and_then(|v| truthy(&v)) {
                        Ok(true) => any = true,
                        Ok(false) => {}
                        Err(e) => err = err.take().or(Some(e)),
                    },
                    MacroKind::ExistsOne => {
                        if truthy(&r?)? {
                            count += 1;
                        }
                    }
                    MacroKind::Filter => {
                        if truthy(&r?)? {
                            out.push(it.into_value());
                        }
                    }
                    MacroKind::Map => match b {
                        Some(bx) => {
                            if truthy(&r?)? {
                                let v = self.eval(bx)?;
                                out.push(v.into_value());
                            }
                        }
                        None => out.push(r?.into_value()),
                    },
                }
                Ok(())
            })();
            self.vars.pop();
            step?;
            if (kind == MacroKind::All && !all) || (kind == MacroKind::Exists && any) {
                break;
            }
        }
        match kind {
            MacroKind::All => {
                if !all {
                    Ok(V::owned(Value::Bool(false)))
                } else if let Some(e) = err {
                    Err(e)
                } else {
                    Ok(V::owned(Value::Bool(true)))
                }
            }
            MacroKind::Exists => {
                if any {
                    Ok(V::owned(Value::Bool(true)))
                } else if let Some(e) = err {
                    Err(e)
                } else {
                    Ok(V::owned(Value::Bool(false)))
                }
            }
            MacroKind::ExistsOne => Ok(V::owned(Value::Bool(count == 1))),
            MacroKind::Filter | MacroKind::Map => Ok(V::owned(Value::Array(out))),
        }
    }

    fn call(&mut self, name: &str, args: &'s [Expr]) -> Result<V<'s>, EvalError> {
        match name {
            "has" => {
                let present = match args.first().map(|a| self.eval(a)) {
                    Some(Ok(v)) => !matches!(v.json(), Some(Value::Null)),
                    Some(Err(EvalError::Missing(_))) | None => false,
                    Some(Err(e)) => return Err(e),
                };
                return Ok(V::owned(Value::Bool(present)));
            }
            "first_of" => {
                for a in args {
                    match self.eval(a) {
                        Ok(v) if !matches!(v.json(), Some(Value::Null)) => return Ok(v),
                        Ok(_) | Err(EvalError::Missing(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                return Ok(V::owned(Value::Null));
            }
            _ => {}
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.eval(a)?);
        }
        let f = |m: &str| EvalError::Function { name: name.to_string(), message: m.to_string() };
        match (name, vals.as_slice()) {
            ("size", [v]) => size(v).map(|n| V::owned(Value::from(n))),
            ("min" | "max" | "avg", [v]) => {
                let Some(Value::Array(items)) = v.json() else { return Err(f("takes a list of numbers")) };
                if items.is_empty() {
                    return Err(f(&format!("`{name}` of an empty list")));
                }
                let mut nums = Vec::with_capacity(items.len());
                for it in items {
                    match it.as_f64() {
                        Some(n) => nums.push((n, it)),
                        None => return Err(f("takes a list of numbers")),
                    }
                }
                Ok(V::owned(match name {
                    "avg" => Value::from(nums.iter().map(|(n, _)| n).sum::<f64>() / nums.len() as f64),
                    "min" => {
                        nums.iter().min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, v)| (*v).clone()).unwrap_or_default()
                    }
                    _ => nums.iter().max_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, v)| (*v).clone()).unwrap_or_default(),
                }))
            }
            ("int", [v]) => to_int(v).map(|n| V::owned(Value::from(n))),
            ("double", [v]) => match v.json() {
                Some(Value::Number(n)) => num_value(n.as_f64().unwrap_or(0.0)),
                Some(Value::String(s)) => num_value(s.trim().parse::<f64>().map_err(|_| f("not a number"))?),
                _ => type_err(format!("cannot convert {} to double", v.kind())),
            },
            ("string", [v]) => Ok(V::owned(Value::String(to_string(v)))),
            ("bool", [v]) => match v.json() {
                Some(Value::Bool(b)) => Ok(V::owned(Value::Bool(*b))),
                Some(Value::String(s)) => match s.as_str() {
                    "true" | "True" | "TRUE" | "t" | "1" => Ok(V::owned(Value::Bool(true))),
                    "false" | "False" | "FALSE" | "f" | "0" => Ok(V::owned(Value::Bool(false))),
                    _ => Err(f("not a boolean")),
                },
                _ => type_err(format!("cannot convert {} to bool", v.kind())),
            },
            ("dyn", [v]) => Ok(v.clone()),
            ("duration", [v]) => match v.json() {
                Some(Value::String(s)) => Dur::parse(s).map(|d| V::Dur(d.as_millis() as i64)).map_err(|e| f(&e)),
                _ => type_err("`duration` needs a string"),
            },
            ("timestamp", [v]) => match v.json() {
                Some(Value::String(s)) => parse_rfc3339(s).map(V::Ts).ok_or_else(|| f("invalid RFC 3339 timestamp")),
                _ => type_err("`timestamp` needs a string"),
            },
            ("contains", [hay, needle]) => match hay.json() {
                Some(Value::Array(items)) => {
                    let n = needle.clone().into_value();
                    Ok(V::owned(Value::Bool(items.iter().any(|x| json_eq(x, &n)))))
                }
                Some(Value::Object(o)) => match needle.json() {
                    Some(Value::String(k)) => Ok(V::owned(Value::Bool(o.contains_key(k)))),
                    _ => type_err("`contains` on a map needs a text key"),
                },
                Some(Value::String(s)) => match needle.json() {
                    Some(Value::String(n)) => Ok(V::owned(Value::Bool(s.contains(n.as_str())))),
                    _ => type_err("`contains` on text needs text"),
                },
                Some(Value::Null) => Ok(V::owned(Value::Bool(false))),
                _ => type_err(format!("`contains` needs text or a list, found {}", hay.kind())),
            },
            ("startsWith" | "endsWith", [s, p]) => match (s.json(), p.json()) {
                (Some(Value::String(s)), Some(Value::String(p))) => {
                    Ok(V::owned(Value::Bool(if name == "startsWith" {
                        s.starts_with(p.as_str())
                    } else {
                        s.ends_with(p.as_str())
                    })))
                }
                (Some(Value::Null), _) => Ok(V::owned(Value::Bool(false))),
                _ => type_err(format!("`{name}` needs text")),
            },
            ("matches", [s, re]) => {
                let (Some(Value::String(s)), Some(Value::String(re))) = (s.json(), re.json()) else {
                    return type_err("`matches` needs strings");
                };
                Ok(V::owned(Value::Bool(self.regexes.get(re)?.is_match(s))))
            }
            ("is", [v, variant]) => {
                let Some(Value::String(want)) = variant.json() else {
                    return type_err("`is` needs a variant name");
                };
                let got = v.json().and_then(agenz_model::TypeTable::variant_of);
                Ok(V::owned(Value::Bool(got == Some(want.as_str()))))
            }
            _ => Err(f("wrong arguments")),
        }
    }

    fn method(&mut self, t: V<'s>, name: &str, args: Vec<V<'s>>) -> Result<V<'s>, EvalError> {
        let f = |m: String| EvalError::Function { name: name.to_string(), message: m };
        let string_arg = |i: usize| -> Result<String, EvalError> {
            match args.get(i).and_then(V::json) {
                Some(Value::String(s)) => Ok(s.clone()),
                _ => Err(f("expected a string argument".into())),
            }
        };
        if name == "size" {
            return size(&t).map(|n| V::owned(Value::from(n)));
        }
        if name == "contains" {
            match t.json() {
                Some(Value::Array(items)) => {
                    let n = args.first().map(|a| a.clone().into_value()).unwrap_or(Value::Null);
                    return Ok(V::owned(Value::Bool(items.iter().any(|x| json_eq(x, &n)))));
                }
                Some(Value::Object(o)) => {
                    let k = string_arg(0)?;
                    return Ok(V::owned(Value::Bool(o.contains_key(&k))));
                }
                _ => {}
            }
        }
        if matches!(t.json(), Some(Value::Null)) && matches!(name, "contains" | "startsWith" | "endsWith" | "matches") {
            return Ok(V::owned(Value::Bool(false)));
        }
        if name == "join" {
            let Some(Value::Array(items)) = t.json() else {
                return type_err(format!("no method `join` on {}", t.kind()));
            };
            let sep = if args.is_empty() { String::new() } else { string_arg(0)? };
            let parts: Vec<String> = items
                .iter()
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            return Ok(V::owned(Value::String(parts.join(&sep))));
        }
        let Some(Value::String(s)) = t.json() else {
            return type_err(format!("no method `{name}` on {}", t.kind()));
        };
        let out = match name {
            "contains" => Value::Bool(s.contains(&string_arg(0)?)),
            "startsWith" => Value::Bool(s.starts_with(&string_arg(0)?)),
            "endsWith" => Value::Bool(s.ends_with(&string_arg(0)?)),
            "matches" => Value::Bool(self.regexes.get(&string_arg(0)?)?.is_match(s)),
            "lowerAscii" => Value::String(s.to_ascii_lowercase()),
            "upperAscii" => Value::String(s.to_ascii_uppercase()),
            "trim" => Value::String(s.trim().to_string()),
            "split" => {
                let sep = string_arg(0)?;
                Value::Array(s.split(sep.as_str()).map(|p| Value::String(p.to_string())).collect())
            }
            "replace" => Value::String(s.replace(&string_arg(0)?, &string_arg(1)?)),
            "indexOf" => {
                let needle = string_arg(0)?;
                Value::from(s.find(&needle).map(|b| s[..b].chars().count() as i64).unwrap_or(-1))
            }
            other => return type_err(format!("no method `{other}` on string")),
        };
        Ok(V::owned(out))
    }
}

fn num_value<'s>(f: f64) -> Result<V<'s>, EvalError> {
    Number::from_f64(f)
        .map(|n| V::owned(Value::Number(n)))
        .ok_or_else(|| EvalError::Type("result is not a finite number".into()))
}

/// A condition's value: yes/no as written; a missing value (null) is false and any
/// other present value true (the checker only lets optional and untyped values
/// through).
fn truthy(v: &V<'_>) -> Result<bool, EvalError> {
    match v.json() {
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::Null) => Ok(false),
        Some(_) => Ok(true),
        None => type_err(format!("expected yes/no, found {}", v.kind())),
    }
}

/// `$refund.partial`: the payload when that choice was picked (`true` for a choice
/// without fields); null (`false` for a choice without fields) otherwise.
fn variant<'s>(v: V<'s>, name: &str, unit: bool) -> V<'s> {
    let missing = || V::owned(if unit { Value::Bool(false) } else { Value::Null });
    match v {
        V::J(Cow::Borrowed(Value::String(s))) if s == name => {
            V::owned(if unit { Value::Bool(true) } else { Value::Object(Map::new()) })
        }
        V::J(Cow::Owned(Value::String(s))) if s == name => {
            V::owned(if unit { Value::Bool(true) } else { Value::Object(Map::new()) })
        }
        V::J(Cow::Borrowed(Value::Object(o))) if o.len() == 1 && o.contains_key(name) => {
            if unit {
                V::owned(Value::Bool(true))
            } else {
                V::J(Cow::Borrowed(o.values().next().expect("one entry")))
            }
        }
        V::J(Cow::Owned(Value::Object(mut o))) if o.len() == 1 && o.contains_key(name) => {
            if unit {
                V::owned(Value::Bool(true))
            } else {
                V::owned(o.remove(name).expect("one entry"))
            }
        }
        _ => missing(),
    }
}

fn size(v: &V<'_>) -> Result<i64, EvalError> {
    match v.json() {
        Some(Value::Null) => Ok(0),
        Some(Value::String(s)) => Ok(s.chars().count() as i64),
        Some(Value::Array(a)) => Ok(a.len() as i64),
        Some(Value::Object(o)) => Ok(o.len() as i64),
        _ => type_err(format!("`size` needs a string, list or map, found {}", v.kind())),
    }
}

fn to_int(v: &V<'_>) -> Result<i64, EvalError> {
    match v {
        V::Ts(ms) => Ok(ms.div_euclid(1000)),
        V::Dur(ms) => Ok(ms / 1000),
        V::J(c) => match c.as_ref() {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(i)
                } else {
                    let f = n.as_f64().unwrap_or(0.0);
                    if f.is_finite() && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
                        Ok(f.trunc() as i64)
                    } else {
                        Err(EvalError::Overflow)
                    }
                }
            }
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map_err(|_| EvalError::Function { name: "int".into(), message: format!("`{s}` is not an integer") }),
            Value::Bool(b) => Ok(*b as i64),
            other => type_err(format!("cannot convert {} to int", agenz_model::json::kind_name(other))),
        },
    }
}

pub(crate) fn to_string(v: &V<'_>) -> String {
    match v {
        V::J(c) => match c.as_ref() {
            Value::String(s) => s.clone(),
            Value::Null => "null".into(),
            other => other.to_string(),
        },
        V::Dur(ms) => Dur::from_millis((*ms).max(0) as u64).to_string(),
        V::Ts(ms) => format_rfc3339(*ms),
    }
}

/// The reference path an expression reads, as written: `$invoice.lines[0].amount`.
pub(crate) fn path_text(e: &Expr) -> String {
    match &e.kind {
        Kind::Ref(r) => format!("${r}"),
        Kind::Ident(n) => n.clone(),
        Kind::Select(i, f) => format!("{}.{f}", path_text(i)),
        Kind::Variant { of, name, .. } => format!("{}.{name}", path_text(of)),
        Kind::Index(a, i) => match &i.kind {
            Kind::Lit(Value::String(k)) => format!("{}[{k:?}]", path_text(a)),
            Kind::Lit(v) => format!("{}[{v}]", path_text(a)),
            _ => format!("{}[…]", path_text(a)),
        },
        _ => "the value".into(),
    }
}

/// The error for reading `key` from `parent` (D-68): a missing path is a step error
/// naming it, e.g. "`$invoice.amount`: `invoice` has no `amount`".
pub(crate) fn missing_key(parent_path: &str, key: &str, parent: Option<&Value>) -> EvalError {
    let name = parent_path.strip_prefix('$').unwrap_or(parent_path);
    let full = if key.starts_with('[') { format!("{parent_path}{key}") } else { format!("{parent_path}.{key}") };
    let why = match parent {
        Some(Value::Object(_)) => format!("`{name}` has no `{}`", key.trim_start_matches('[').trim_end_matches(']')),
        Some(Value::Null) | None => format!("`{name}` is not set"),
        Some(other) => format!("`{name}` is {}, which has no fields", agenz_model::json::kind_name(other)),
    };
    EvalError::Missing(format!("`{full}`: {why}"))
}

/// `.field` of a record or map; reading a key the value does not have, or any key of
/// null or of a non-object, is an error naming the path.
fn select<'s>(v: V<'s>, field: &str, parent: &Expr) -> Result<V<'s>, EvalError> {
    match v {
        V::J(Cow::Borrowed(Value::Object(o))) => match o.get(field) {
            Some(x) => Ok(V::J(Cow::Borrowed(x))),
            None => Err(missing_key(&path_text(parent), field, Some(&Value::Object(Map::new())))),
        },
        V::J(Cow::Owned(Value::Object(mut o))) => match o.remove(field) {
            Some(x) => Ok(V::owned(x)),
            None => Err(missing_key(&path_text(parent), field, Some(&Value::Object(Map::new())))),
        },
        V::J(c) => Err(missing_key(&path_text(parent), field, Some(c.as_ref()))),
        other => type_err(format!("cannot read `{field}` from {}", other.kind())),
    }
}

fn index<'s>(a: V<'s>, i: V<'s>, parent: &Expr) -> Result<V<'s>, EvalError> {
    match (a, i.json()) {
        (V::J(Cow::Borrowed(Value::Array(arr))), Some(Value::Number(n))) => {
            let idx = n.as_i64().ok_or_else(|| EvalError::Type("list index must be an int".into()))?;
            if idx < 0 || idx as usize >= arr.len() {
                return Err(EvalError::Index { index: idx, size: arr.len() });
            }
            Ok(V::J(Cow::Borrowed(&arr[idx as usize])))
        }
        (V::J(Cow::Owned(Value::Array(mut arr))), Some(Value::Number(n))) => {
            let idx = n.as_i64().ok_or_else(|| EvalError::Type("list index must be an int".into()))?;
            if idx < 0 || idx as usize >= arr.len() {
                return Err(EvalError::Index { index: idx, size: arr.len() });
            }
            Ok(V::owned(arr.swap_remove(idx as usize)))
        }
        (obj @ V::J(_), Some(Value::String(k))) => {
            let k = k.clone();
            select(obj, &k, parent)
        }
        (V::J(c), Some(i)) if c.is_null() => Err(missing_key(&path_text(parent), &format!("[{i}]"), None)),
        (a, _) => type_err(format!("cannot index {}", a.kind())),
    }
}

fn binary<'s>(op: BinOp, a: V<'s>, b: V<'s>) -> Result<V<'s>, EvalError> {
    use BinOp::*;
    let bool_v = |x: bool| Ok(V::owned(Value::Bool(x)));
    match op {
        Eq => bool_v(equal(&a, &b)),
        Ne => bool_v(!equal(&a, &b)),
        Lt | Le | Gt | Ge => {
            let ord = compare(&a, &b)?;
            bool_v(match op {
                Lt => ord == Ordering::Less,
                Le => ord != Ordering::Greater,
                Gt => ord == Ordering::Greater,
                _ => ord != Ordering::Less,
            })
        }
        In => match b.json() {
            Some(Value::Array(items)) => {
                let needle = a.into_value();
                bool_v(items.iter().any(|x| json_eq(x, &needle)))
            }
            Some(Value::Object(o)) => match a.json() {
                Some(Value::String(k)) => bool_v(o.contains_key(k)),
                _ => type_err("`in` on a map needs a string key"),
            },
            _ => type_err(format!("`in` needs a list or map, found {}", b.kind())),
        },
        Add | Sub | Mul | Div | Rem => arith(op, a, b),
    }
}

fn equal(a: &V<'_>, b: &V<'_>) -> bool {
    match (a, b) {
        (V::J(x), V::J(y)) => json_eq(x, y),
        (V::Dur(x), V::Dur(y)) | (V::Ts(x), V::Ts(y)) => x == y,
        _ => false,
    }
}

fn compare(a: &V<'_>, b: &V<'_>) -> Result<Ordering, EvalError> {
    match (a, b) {
        (V::Dur(x), V::Dur(y)) | (V::Ts(x), V::Ts(y)) => Ok(x.cmp(y)),
        (V::J(x), V::J(y)) => match (x.as_ref(), y.as_ref()) {
            (Value::Number(p), Value::Number(q)) => {
                num_cmp(p, q).ok_or_else(|| EvalError::Type("cannot compare NaN".into()))
            }
            (Value::String(p), Value::String(q)) => Ok(p.cmp(q)),
            (Value::Bool(p), Value::Bool(q)) => Ok(p.cmp(q)),
            _ => type_err(format!("cannot compare {} and {}", a.kind(), b.kind())),
        },
        _ => type_err(format!("cannot compare {} and {}", a.kind(), b.kind())),
    }
}

fn arith<'s>(op: BinOp, a: V<'s>, b: V<'s>) -> Result<V<'s>, EvalError> {
    use BinOp::*;
    match (&a, &b) {
        (V::Dur(x), V::Dur(y)) => {
            return match op {
                Add => Ok(V::Dur(x.checked_add(*y).ok_or(EvalError::Overflow)?)),
                Sub => Ok(V::Dur(x.checked_sub(*y).ok_or(EvalError::Overflow)?)),
                _ => type_err("unsupported duration arithmetic"),
            };
        }
        (V::Ts(t), V::Dur(d)) => {
            return match op {
                Add => Ok(V::Ts(t + d)),
                Sub => Ok(V::Ts(t - d)),
                _ => type_err("unsupported timestamp arithmetic"),
            };
        }
        (V::Dur(d), V::Ts(t)) if op == Add => return Ok(V::Ts(t + d)),
        (V::Ts(x), V::Ts(y)) if op == Sub => return Ok(V::Dur(x - y)),
        _ => {}
    }
    let (Some(x), Some(y)) = (a.json(), b.json()) else {
        return type_err(format!("operator cannot be applied to {} and {}", a.kind(), b.kind()));
    };
    match (x, y) {
        (Value::Number(p), Value::Number(q)) => {
            if let (Some(i), Some(j)) = (p.as_i64(), q.as_i64()) {
                let r = match op {
                    Add => i.checked_add(j),
                    Sub => i.checked_sub(j),
                    Mul => i.checked_mul(j),
                    Div => {
                        if j == 0 {
                            return Err(EvalError::DivisionByZero);
                        }
                        i.checked_div(j)
                    }
                    Rem => {
                        if j == 0 {
                            return Err(EvalError::DivisionByZero);
                        }
                        i.checked_rem(j)
                    }
                    _ => unreachable!(),
                };
                return r.map(|v| V::owned(Value::from(v))).ok_or(EvalError::Overflow);
            }
            let (f, g) = (p.as_f64().unwrap_or(0.0), q.as_f64().unwrap_or(0.0));
            match op {
                Add => num_value(f + g),
                Sub => num_value(f - g),
                Mul => num_value(f * g),
                Div => {
                    if g == 0.0 {
                        Err(EvalError::DivisionByZero)
                    } else {
                        num_value(f / g)
                    }
                }
                _ => type_err("`%` needs integers"),
            }
        }
        (Value::String(p), Value::String(q)) if op == Add => Ok(V::owned(Value::String(format!("{p}{q}")))),
        (Value::Array(p), Value::Array(q)) if op == Add => {
            let mut out = p.clone();
            out.extend(q.iter().cloned());
            Ok(V::owned(Value::Array(out)))
        }
        _ => type_err(format!("operator cannot be applied to {} and {}", a.kind(), b.kind())),
    }
}

/// The constant value of a literal-only expression, if it is one.
pub(crate) fn const_value(e: &Expr) -> Option<Value> {
    match &e.kind {
        Kind::Lit(v) => Some(v.clone()),
        Kind::List(items) => items.iter().map(const_value).collect::<Option<Vec<_>>>().map(Value::Array),
        Kind::Map(entries) => {
            let mut m = Map::new();
            for (k, v) in entries {
                let Value::String(ks) = const_value(k)? else { return None };
                m.insert(ks, const_value(v)?);
            }
            Some(Value::Object(m))
        }
        Kind::Ident(n) => Some(Value::String(n.clone())),
        _ => None,
    }
}
