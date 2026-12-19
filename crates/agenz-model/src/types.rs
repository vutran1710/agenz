//! Value types and checking JSON values against them.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::json::{canonical_cmp, json_eq, kind_name, normalize_number};

/// A value type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "of", rename_all = "snake_case")]
pub enum Ty {
    Bool,
    Int,
    Number,
    String,
    /// Any JSON value, unchecked.
    Json,
    /// The type of the `null` literal.
    Null,
    Optional(Box<Ty>),
    /// A JSON array; the value view of `list<T>` and `set<T>`.
    List(Box<Ty>),
    /// A JSON object keyed by `string` or by the variants of a unit-only sum type.
    Map(Box<Ty>, Box<Ty>),
    /// An inline record.
    Record(Arc<RecordTy>),
    /// A declared record or sum type.
    Named(String),
    /// The answer of an ask with `allow_other: true`: a `T` or `{"other": text}`.
    OrCustom(Box<Ty>),
    /// `Result<T, Error>`: `{"Ok": T}` or `{"Err": {kind, message, step}}`.
    Result(Box<Ty>),
}

/// A record: named, typed fields. `Optional` fields may be absent.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct RecordTy {
    pub fields: IndexMap<String, Ty>,
}

impl RecordTy {
    pub fn new(fields: IndexMap<String, Ty>) -> Self {
        RecordTy { fields }
    }
}

/// A sum type. Unit variants have no payload.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct SumTy {
    pub variants: IndexMap<String, Option<RecordTy>>,
}

impl SumTy {
    pub fn unit_only(&self) -> bool {
        self.variants.values().all(Option::is_none)
    }
}

/// A declared type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TypeDef {
    Record(RecordTy),
    Sum(SumTy),
}

/// A type-check failure at a JSON path.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[error("{}expected {expected}, found {found}", if path.is_empty() { String::new() } else { format!("at `{path}`: ") })]
pub struct TypeErr {
    pub path: String,
    pub expected: String,
    pub found: String,
}

impl TypeErr {
    fn new(path: &str, expected: impl Into<String>, found: impl Into<String>) -> Self {
        TypeErr { path: path.to_string(), expected: expected.into(), found: found.into() }
    }
}

/// The declared types of a program.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct TypeTable {
    pub defs: IndexMap<String, TypeDef>,
}

const MAX_DEPTH: usize = 64;

fn join(path: &str, seg: &str) -> String {
    if path.is_empty() { seg.to_string() } else { format!("{path}.{seg}") }
}

fn index(path: &str, i: usize) -> String {
    format!("{path}[{i}]")
}

impl TypeTable {
    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.defs.get(name)
    }

    pub fn sum(&self, name: &str) -> Option<&SumTy> {
        match self.defs.get(name) {
            Some(TypeDef::Sum(s)) => Some(s),
            _ => None,
        }
    }

    pub fn record(&self, name: &str) -> Option<&RecordTy> {
        match self.defs.get(name) {
            Some(TypeDef::Record(r)) => Some(r),
            _ => None,
        }
    }

    /// The sum type a type refers to, if any (looking through `Optional`).
    pub fn sum_of<'a>(&'a self, ty: &'a Ty) -> Option<(&'a str, &'a SumTy)> {
        match ty {
            Ty::Named(n) => self.sum(n).map(|s| (n.as_str(), s)),
            Ty::Optional(t) => self.sum_of(t),
            _ => None,
        }
    }

    /// The record fields of a type, if it is a record (inline or declared).
    pub fn record_of<'a>(&'a self, ty: &'a Ty) -> Option<&'a RecordTy> {
        match ty {
            Ty::Record(r) => Some(r),
            Ty::Named(n) => self.record(n),
            Ty::Optional(t) => self.record_of(t),
            _ => None,
        }
    }

    /// Check `value` against `ty`, returning its normalized form: integral floats as
    /// ints, sets left as given (the reducer orders them), unit variants as strings.
    pub fn conform(&self, ty: &Ty, value: Value) -> Result<Value, TypeErr> {
        self.conform_at(ty, value, "", 0)
    }

    fn conform_at(&self, ty: &Ty, value: Value, path: &str, depth: usize) -> Result<Value, TypeErr> {
        if depth > MAX_DEPTH {
            return Err(TypeErr::new(path, ty.to_string(), "value nested too deeply"));
        }
        match ty {
            Ty::Json => Ok(value),
            Ty::Null => match value {
                Value::Null => Ok(Value::Null),
                v => Err(TypeErr::new(path, "null", kind_name(&v))),
            },
            Ty::Bool => match value {
                Value::Bool(_) => Ok(value),
                v => Err(TypeErr::new(path, "bool", kind_name(&v))),
            },
            Ty::Int => match &value {
                Value::Number(n) => {
                    let m = normalize_number(n);
                    if m.is_i64() || m.is_u64() {
                        Ok(Value::Number(m))
                    } else {
                        Err(TypeErr::new(path, "int", "number"))
                    }
                }
                v => Err(TypeErr::new(path, "int", kind_name(v))),
            },
            Ty::Number => match value {
                Value::Number(_) => Ok(value),
                v => Err(TypeErr::new(path, "number", kind_name(&v))),
            },
            Ty::String => match value {
                Value::String(_) => Ok(value),
                v => Err(TypeErr::new(path, "string", kind_name(&v))),
            },
            Ty::Optional(t) => match value {
                Value::Null => Ok(Value::Null),
                v => self.conform_at(t, v, path, depth + 1),
            },
            Ty::List(t) => match value {
                Value::Array(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for (i, it) in items.into_iter().enumerate() {
                        out.push(self.conform_at(t, it, &index(path, i), depth + 1)?);
                    }
                    Ok(Value::Array(out))
                }
                v => Err(TypeErr::new(path, ty.to_string(), kind_name(&v))),
            },
            Ty::Map(k, v) => match value {
                Value::Object(o) => {
                    let mut out = Map::new();
                    for (key, val) in o {
                        self.check_key(k, &key, path)?;
                        let p = join(path, &key);
                        out.insert(key, self.conform_at(v, val, &p, depth + 1)?);
                    }
                    Ok(Value::Object(out))
                }
                v => Err(TypeErr::new(path, ty.to_string(), kind_name(&v))),
            },
            Ty::Record(r) => self.conform_record(r, value, path, depth, &ty.to_string()),
            Ty::Named(n) => match self.defs.get(n) {
                Some(TypeDef::Record(r)) => self.conform_record(r, value, path, depth, n),
                Some(TypeDef::Sum(s)) => self.conform_sum(n, s, value, path, depth),
                None => Err(TypeErr::new(path, n.clone(), "undeclared type")),
            },
            Ty::OrCustom(t) => {
                if let Value::Object(o) = &value
                    && o.len() == 1
                    && let Some(c) = o.get(crate::ask::OTHER)
                {
                    return match c {
                        Value::String(_) => Ok(value),
                        other => Err(TypeErr::new(&join(path, crate::ask::OTHER), "string", kind_name(other))),
                    };
                }
                self.conform_at(t, value, path, depth + 1)
            }
            Ty::Result(t) => match value {
                Value::Object(mut o) if o.len() == 1 => {
                    if let Some(v) = o.remove("Ok") {
                        let v = self.conform_at(t, v, &join(path, "Ok"), depth + 1)?;
                        let mut m = Map::new();
                        m.insert("Ok".into(), v);
                        Ok(Value::Object(m))
                    } else if let Some(e) = o.remove("Err") {
                        let mut m = Map::new();
                        m.insert("Err".into(), e);
                        Ok(Value::Object(m))
                    } else {
                        Err(TypeErr::new(path, ty.to_string(), "object without Ok or Err"))
                    }
                }
                v => Err(TypeErr::new(path, ty.to_string(), kind_name(&v))),
            },
        }
    }

    /// Check a map key against a map key type (`string` or a unit-only sum).
    pub fn check_key(&self, key_ty: &Ty, key: &str, path: &str) -> Result<(), TypeErr> {
        match key_ty {
            Ty::String => Ok(()),
            Ty::Named(n) => match self.sum(n) {
                Some(s) if s.variants.get(key).is_some_and(Option::is_none) => Ok(()),
                Some(_) => Err(TypeErr::new(&join(path, key), format!("a key of {n}"), format!("`{key}`"))),
                None => Err(TypeErr::new(path, n.clone(), "undeclared key type")),
            },
            other => Err(TypeErr::new(path, "string or unit-only sum key", other.to_string())),
        }
    }

    fn conform_record(
        &self,
        r: &RecordTy,
        value: Value,
        path: &str,
        depth: usize,
        name: &str,
    ) -> Result<Value, TypeErr> {
        let Value::Object(mut o) = value else {
            return Err(TypeErr::new(path, name.to_string(), kind_name(&value)));
        };
        let mut out = Map::new();
        for (f, fty) in &r.fields {
            match o.remove(f) {
                Some(Value::Null) if matches!(fty, Ty::Optional(_) | Ty::Json | Ty::Null) => {
                    out.insert(f.clone(), Value::Null);
                }
                Some(v) => {
                    out.insert(f.clone(), self.conform_at(fty, v, &join(path, f), depth + 1)?);
                }
                None => {
                    if !matches!(fty, Ty::Optional(_)) {
                        return Err(TypeErr::new(&join(path, f), fty.to_string(), "missing field"));
                    }
                }
            }
        }
        if let Some(extra) = o.keys().next() {
            return Err(TypeErr::new(&join(path, extra), format!("no field `{extra}` in {name}"), "unknown field"));
        }
        Ok(Value::Object(out))
    }

    fn conform_sum(&self, name: &str, s: &SumTy, value: Value, path: &str, depth: usize) -> Result<Value, TypeErr> {
        match value {
            Value::String(v) => match s.variants.get(&v) {
                Some(None) => Ok(Value::String(v)),
                Some(Some(rec)) => {
                    // A payload variant given bare is accepted when its payload is all-optional.
                    let payload = self.conform_record(rec, Value::Object(Map::new()), &join(path, &v), depth, &v)?;
                    let mut m = Map::new();
                    m.insert(v, payload);
                    Ok(Value::Object(m))
                }
                None => Err(TypeErr::new(path, format!("a variant of {name}"), format!("`{v}`"))),
            },
            Value::Object(mut o) if o.len() == 1 => {
                let k = o.keys().next().cloned().expect("one entry");
                let payload = o.remove(&k).expect("one entry");
                match s.variants.get(&k) {
                    Some(None) => match payload {
                        Value::Null => Ok(Value::String(k)),
                        Value::Object(p) if p.is_empty() => Ok(Value::String(k)),
                        other => Err(TypeErr::new(&join(path, &k), "no payload", kind_name(&other))),
                    },
                    Some(Some(rec)) => {
                        let p = self.conform_record(rec, payload, &join(path, &k), depth + 1, &k)?;
                        let mut m = Map::new();
                        m.insert(k, p);
                        Ok(Value::Object(m))
                    }
                    None => Err(TypeErr::new(path, format!("a variant of {name}"), format!("`{k}`"))),
                }
            }
            v => Err(TypeErr::new(path, format!("a variant of {name}"), kind_name(&v))),
        }
    }

    /// The variant name of a sum value (`"A"` or `{"A": {...}}`).
    pub fn variant_of(value: &Value) -> Option<&str> {
        match value {
            Value::String(s) => Some(s),
            Value::Object(o) if o.len() == 1 => o.keys().next().map(String::as_str),
            _ => None,
        }
    }

    /// Whether a value of type `from` may be used where `to` is expected. `json` is
    /// assignable both ways (checked at run time).
    pub fn assignable(&self, from: &Ty, to: &Ty) -> bool {
        self.assignable_at(from, to, 0)
    }

    fn assignable_at(&self, from: &Ty, to: &Ty, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if from == to {
            return true;
        }
        match (from, to) {
            (_, Ty::Json) | (Ty::Json, _) => true,
            (Ty::Int, Ty::Number) => true,
            (Ty::Null, Ty::Optional(_)) => true,
            (Ty::Optional(a), Ty::Optional(b)) => self.assignable_at(a, b, depth + 1),
            (a, Ty::Optional(b)) => self.assignable_at(a, b, depth + 1),
            (Ty::List(a), Ty::List(b)) => self.assignable_at(a, b, depth + 1),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => {
                (k1 == k2 || **k2 == Ty::String) && self.assignable_at(v1, v2, depth + 1)
            }
            (Ty::OrCustom(a), Ty::OrCustom(b)) => self.assignable_at(a, b, depth + 1),
            (Ty::Result(a), Ty::Result(b)) => self.assignable_at(a, b, depth + 1),
            (Ty::Named(a), Ty::Named(b)) => {
                if a == b {
                    return true;
                }
                match (self.record(a), self.record(b)) {
                    (Some(ra), Some(rb)) => self.record_assignable(ra, rb, depth),
                    _ => false,
                }
            }
            (Ty::Named(a), Ty::Record(rb)) => self.record(a).is_some_and(|ra| self.record_assignable(ra, rb, depth)),
            (Ty::Record(ra), Ty::Named(b)) => self.record(b).is_some_and(|rb| self.record_assignable(ra, rb, depth)),
            (Ty::Record(ra), Ty::Record(rb)) => self.record_assignable(ra, rb, depth),
            _ => false,
        }
    }

    fn record_assignable(&self, from: &RecordTy, to: &RecordTy, depth: usize) -> bool {
        for (f, tty) in &to.fields {
            match from.fields.get(f) {
                Some(fty) => {
                    if !self.assignable_at(fty, tty, depth + 1) {
                        return false;
                    }
                }
                None => {
                    if !matches!(tty, Ty::Optional(_)) {
                        return false;
                    }
                }
            }
        }
        from.fields.keys().all(|k| to.fields.contains_key(k))
    }

    /// The least common supertype of two types, falling back to `json`.
    pub fn unify(&self, a: &Ty, b: &Ty) -> Ty {
        if self.assignable(a, b) && !matches!(a, Ty::Json) {
            return b.clone();
        }
        if self.assignable(b, a) && !matches!(b, Ty::Json) {
            return a.clone();
        }
        match (a, b) {
            (Ty::Null, t) | (t, Ty::Null) => Ty::Optional(Box::new(t.clone())),
            _ => Ty::Json,
        }
    }
}

/// Sort and deduplicate an array in canonical order (the value form of `set<T>`).
pub fn canonical_set(items: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(items.len());
    let mut sorted = items;
    sorted.sort_by(canonical_cmp);
    for it in sorted {
        if !out.last().is_some_and(|l| json_eq(l, &it)) {
            out.push(it);
        }
    }
    out
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Bool => f.write_str("bool"),
            Ty::Int => f.write_str("int"),
            Ty::Number => f.write_str("number"),
            Ty::String => f.write_str("string"),
            Ty::Json => f.write_str("json"),
            Ty::Null => f.write_str("null"),
            Ty::Optional(t) => write!(f, "{t}?"),
            Ty::List(t) => write!(f, "list<{t}>"),
            Ty::Map(k, v) => write!(f, "map<{k}, {v}>"),
            Ty::Record(r) => {
                f.write_str("{ ")?;
                for (i, (k, v)) in r.fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                f.write_str(" }")
            }
            Ty::Named(n) => f.write_str(n),
            Ty::OrCustom(t) => write!(f, "One<{t}>"),
            Ty::Result(t) => write!(f, "Result<{t}>"),
        }
    }
}

impl Ty {
    pub fn list(t: Ty) -> Ty {
        Ty::List(Box::new(t))
    }
    pub fn optional(t: Ty) -> Ty {
        match t {
            Ty::Optional(_) | Ty::Json | Ty::Null => t,
            t => Ty::Optional(Box::new(t)),
        }
    }
    pub fn record(fields: impl IntoIterator<Item = (String, Ty)>) -> Ty {
        Ty::Record(Arc::new(RecordTy { fields: fields.into_iter().collect() }))
    }
    /// What an `on_max_tool_rounds:` target receives from a prompt step that received
    /// `input`: `{ input, calls: [{ tool, with, result }] }`, the step's work so far.
    pub fn tool_work(input: Ty) -> Ty {
        let call = Ty::record([
            ("tool".to_string(), Ty::String),
            ("with".to_string(), Ty::Json),
            ("result".to_string(), Ty::Json),
        ]);
        Ty::record([("input".to_string(), input), ("calls".to_string(), Ty::list(call))])
    }
    pub fn is_numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Number)
    }
    /// The type without an outer `Optional`.
    pub fn strip_optional(&self) -> &Ty {
        match self {
            Ty::Optional(t) => t,
            t => t,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::{fixture, rstest};
    use serde_json::json;

    #[fixture]
    fn table() -> TypeTable {
        let mut defs = IndexMap::new();
        defs.insert(
            "Message".into(),
            TypeDef::Record(RecordTy {
                fields: [("role".to_string(), Ty::String), ("text".to_string(), Ty::String)].into_iter().collect(),
            }),
        );
        defs.insert(
            "Decision".into(),
            TypeDef::Sum(SumTy {
                variants: [
                    ("Approve".to_string(), None),
                    (
                        "Reject".to_string(),
                        Some(RecordTy { fields: [("reason".to_string(), Ty::String)].into_iter().collect() }),
                    ),
                ]
                .into_iter()
                .collect(),
            }),
        );
        defs.insert(
            "Route".into(),
            TypeDef::Sum(SumTy {
                variants: [("billing".to_string(), None), ("tech".to_string(), None)].into_iter().collect(),
            }),
        );
        TypeTable { defs }
    }

    fn named(name: &str) -> Ty {
        Ty::Named(name.into())
    }

    fn route_map() -> Ty {
        Ty::Map(Box::new(named("Route")), Box::new(Ty::Int))
    }

    fn or_custom_decision() -> Ty {
        Ty::OrCustom(Box::new(named("Decision")))
    }

    #[rstest]
    #[case::int_from_whole_float(Ty::Int, json!(3.0), json!(3))]
    #[case::optional_null(Ty::optional(Ty::Int), json!(null), json!(null))]
    #[case::sum_bare_variant(named("Decision"), json!("Approve"), json!("Approve"))]
    #[case::sum_empty_payload_to_bare(named("Decision"), json!({"Approve": {}}), json!("Approve"))]
    fn conform_normalizes(table: TypeTable, #[case] ty: Ty, #[case] input: Value, #[case] expected: Value) {
        assert_eq!(table.conform(&ty, input).unwrap(), expected);
    }

    #[rstest]
    #[case::number_from_int(Ty::Number, json!(3))]
    #[case::record_complete(named("Message"), json!({"role": "user", "text": "hi"}))]
    #[case::sum_variant_with_payload(named("Decision"), json!({"Reject": {"reason": "dup"}}))]
    #[case::map_with_sum_key(route_map(), json!({"billing": 1}))]
    #[case::or_custom_free_text(or_custom_decision(), json!({"other": "free text"}))]
    #[case::or_custom_variant(or_custom_decision(), json!("Approve"))]
    fn conform_accepts(table: TypeTable, #[case] ty: Ty, #[case] input: Value) {
        assert!(table.conform(&ty, input).is_ok());
    }

    #[rstest]
    #[case::int_from_fraction(Ty::Int, json!(3.5))]
    #[case::string_from_int(Ty::String, json!(1))]
    #[case::sum_payload_missing_field(named("Decision"), json!({"Reject": {}}))]
    #[case::sum_unknown_variant(named("Decision"), json!("Maybe"))]
    #[case::map_unknown_sum_key(route_map(), json!({"sales": 1}))]
    #[case::or_custom_non_string(or_custom_decision(), json!({"other": 1}))]
    fn conform_rejects(table: TypeTable, #[case] ty: Ty, #[case] input: Value) {
        assert!(table.conform(&ty, input).is_err());
    }

    #[rstest]
    #[case::record_missing_field(named("Message"), json!({"role": "user"}), "text")]
    #[case::record_extra_field(named("Message"), json!({"role": "user", "text": "x", "extra": 1}), "extra")]
    fn conform_error_path(table: TypeTable, #[case] ty: Ty, #[case] input: Value, #[case] path: &str) {
        let e = table.conform(&ty, input).unwrap_err();
        assert_eq!(e.path, path);
    }

    #[rstest]
    #[case::int_to_number(Ty::Int, Ty::Number, true)]
    #[case::number_to_int(Ty::Number, Ty::Int, false)]
    #[case::int_to_optional_number(Ty::Int, Ty::optional(Ty::Number), true)]
    #[case::null_to_optional_int(Ty::Null, Ty::optional(Ty::Int), true)]
    #[case::inline_record_to_named(
        Ty::record([("role".to_string(), Ty::String), ("text".to_string(), Ty::String)]),
        named("Message"),
        true
    )]
    #[case::different_sums(named("Decision"), named("Route"), false)]
    fn assignability(table: TypeTable, #[case] from: Ty, #[case] to: Ty, #[case] expected: bool) {
        assert_eq!(table.assignable(&from, &to), expected);
    }

    #[test]
    fn set_canonical() {
        assert_eq!(canonical_set(vec![json!("b"), json!("a"), json!("b")]), vec![json!("a"), json!("b")]);
    }
}
