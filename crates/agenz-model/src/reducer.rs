//! State field types and their reducer laws.
//!
//! | Field type  | Combine     | Identity | Commutative | Idempotent |
//! |-------------|-------------|----------|-------------|------------|
//! | `list<T>`   | append      | `[]`     | no          | no         |
//! | `set<T>`    | union       | `[]`     | yes         | yes        |
//! | `sum<N>`    | `+`         | `0`      | yes         | no         |
//! | `max<N>`    | max         | unset    | yes         | yes        |
//! | `min<N>`    | min         | unset    | yes         | yes        |
//! | `last<T>`   | right wins  | unset    | no          | yes        |
//! | `map<K, R>` | per key `R` | `{}`     | as `R`      | as `R`     |

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::json::num_cmp;
use crate::types::{Ty, TypeErr, TypeTable, canonical_set};

/// The numeric type of `sum`, `max` and `min`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumTy {
    Int,
    Number,
}

impl NumTy {
    pub fn ty(self) -> Ty {
        match self {
            NumTy::Int => Ty::Int,
            NumTy::Number => Ty::Number,
        }
    }
}

/// A state field's type: a reducer wrapping a value type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "reducer", rename_all = "snake_case")]
pub enum FieldType {
    Last { of: Ty },
    List { of: Ty },
    Set { of: Ty },
    Sum { of: NumTy },
    Max { of: NumTy },
    Min { of: NumTy },
    Map { key: Ty, inner: Box<FieldType> },
}

impl FieldType {
    /// The type `$field` reads as.
    pub fn value_ty(&self) -> Ty {
        match self {
            FieldType::Last { of } => of.clone(),
            FieldType::List { of } | FieldType::Set { of } => Ty::List(Box::new(of.clone())),
            FieldType::Sum { of } | FieldType::Max { of } | FieldType::Min { of } => of.ty(),
            FieldType::Map { key, inner } => Ty::Map(Box::new(key.clone()), Box::new(inner.value_ty())),
        }
    }

    /// The identity a field starts at, or `None` when it starts unset.
    pub fn identity(&self) -> Option<Value> {
        match self {
            FieldType::List { .. } | FieldType::Set { .. } => Some(Value::Array(vec![])),
            FieldType::Sum { .. } => Some(Value::Number(Number::from(0))),
            FieldType::Map { .. } => Some(Value::Object(Map::new())),
            FieldType::Max { .. } | FieldType::Min { .. } | FieldType::Last { .. } => None,
        }
    }

    pub fn commutative(&self) -> bool {
        match self {
            FieldType::List { .. } | FieldType::Last { .. } => false,
            FieldType::Set { .. } | FieldType::Sum { .. } | FieldType::Max { .. } | FieldType::Min { .. } => true,
            FieldType::Map { inner, .. } => inner.commutative(),
        }
    }

    pub fn idempotent(&self) -> bool {
        match self {
            FieldType::List { .. } | FieldType::Sum { .. } => false,
            FieldType::Set { .. } | FieldType::Max { .. } | FieldType::Min { .. } | FieldType::Last { .. } => true,
            FieldType::Map { inner, .. } => inner.idempotent(),
        }
    }

    /// Whether the field's value type is optional (reading it unset yields `null`).
    pub fn reads_optional(&self) -> bool {
        matches!(self, FieldType::Last { of: Ty::Optional(_) | Ty::Json })
    }

    /// Static check: may a value of type `written` be written to this field?
    pub fn accepts(&self, types: &TypeTable, written: &Ty) -> bool {
        if matches!(written, Ty::Json) {
            return true;
        }
        match self {
            FieldType::Last { of } => types.assignable(written, of),
            FieldType::List { of } | FieldType::Set { of } => {
                types.assignable(written, of) || matches!(written, Ty::List(e) if types.assignable(e, of))
            }
            FieldType::Sum { of } | FieldType::Max { of } | FieldType::Min { of } => {
                types.assignable(written, &of.ty())
            }
            FieldType::Map { key, inner } => match written {
                Ty::Map(k, v) => (**k == *key || matches!(**k, Ty::Json)) && inner.accepts(types, v),
                Ty::Record(r) => r.fields.values().all(|v| inner.accepts(types, v)) && *key == Ty::String,
                _ => false,
            },
        }
    }

    /// Apply one write through the reducer.
    pub fn combine(&self, types: &TypeTable, current: Option<Value>, write: Value) -> Result<Value, TypeErr> {
        match self {
            FieldType::Last { of } => types.conform(of, write),
            FieldType::List { of } => {
                let mut items = match current {
                    Some(Value::Array(a)) => a,
                    _ => vec![],
                };
                items.extend(Self::items(types, of, write)?);
                Ok(Value::Array(items))
            }
            FieldType::Set { of } => {
                let mut items = match current {
                    Some(Value::Array(a)) => a,
                    _ => vec![],
                };
                items.extend(Self::items(types, of, write)?);
                Ok(Value::Array(canonical_set(items)))
            }
            FieldType::Sum { of } => {
                let w = types.conform(&of.ty(), write)?;
                let cur = current.unwrap_or(Value::Number(Number::from(0)));
                add(&cur, &w)
            }
            FieldType::Max { of } | FieldType::Min { of } => {
                let w = types.conform(&of.ty(), write)?;
                let Some(cur) = current else { return Ok(w) };
                let (Value::Number(a), Value::Number(b)) = (&cur, &w) else { return Ok(w) };
                let ord = num_cmp(a, b).unwrap_or(Ordering::Equal);
                let keep_cur = match self {
                    FieldType::Max { .. } => ord != Ordering::Less,
                    _ => ord != Ordering::Greater,
                };
                Ok(if keep_cur { cur } else { w })
            }
            FieldType::Map { key, inner } => {
                let Value::Object(w) = write else {
                    return Err(TypeErr {
                        path: String::new(),
                        expected: format!("an object for {self}"),
                        found: crate::json::kind_name(&write).into(),
                    });
                };
                let mut cur = match current {
                    Some(Value::Object(o)) => o,
                    _ => Map::new(),
                };
                for (k, v) in w {
                    types.check_key(key, &k, "")?;
                    let prev = cur.remove(&k).or_else(|| inner.identity());
                    let next = inner.combine(types, prev, v).map_err(|mut e| {
                        e.path = if e.path.is_empty() { k.clone() } else { format!("{k}.{}", e.path) };
                        e
                    })?;
                    cur.insert(k, next);
                }
                Ok(Value::Object(cur))
            }
        }
    }

    /// The items a write to `list<T>` / `set<T>` contributes: one `T`, or every element
    /// of a list of `T`.
    fn items(types: &TypeTable, of: &Ty, write: Value) -> Result<Vec<Value>, TypeErr> {
        if let Value::Array(arr) = &write {
            let all: Result<Vec<Value>, TypeErr> = arr.iter().map(|x| types.conform(of, x.clone())).collect();
            match all {
                Ok(v) => return Ok(v),
                Err(e) => {
                    // An array may itself be one item (list<list<T>>).
                    return types.conform(of, write).map(|v| vec![v]).map_err(|_| e);
                }
            }
        }
        Ok(vec![types.conform(of, write)?])
    }
}

fn add(a: &Value, b: &Value) -> Result<Value, TypeErr> {
    let (Value::Number(x), Value::Number(y)) = (a, b) else {
        return Err(TypeErr { path: String::new(), expected: "number".into(), found: "non-number".into() });
    };
    if let (Some(p), Some(q)) = (x.as_i64(), y.as_i64()) {
        return p.checked_add(q).map(|s| Value::Number(Number::from(s))).ok_or_else(|| TypeErr {
            path: String::new(),
            expected: "int within 64 bits".into(),
            found: "overflow".into(),
        });
    }
    let s = x.as_f64().unwrap_or(0.0) + y.as_f64().unwrap_or(0.0);
    Number::from_f64(s).map(Value::Number).ok_or_else(|| TypeErr {
        path: String::new(),
        expected: "finite number".into(),
        found: "non-finite".into(),
    })
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FieldType::Last { of } => write!(f, "last<{of}>"),
            FieldType::List { of } => write!(f, "list<{of}>"),
            FieldType::Set { of } => write!(f, "set<{of}>"),
            FieldType::Sum { of } => write!(f, "sum<{}>", of.ty()),
            FieldType::Max { of } => write!(f, "max<{}>", of.ty()),
            FieldType::Min { of } => write!(f, "min<{}>", of.ty()),
            FieldType::Map { key, inner } => write!(f, "map<{key}, {inner}>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::json;

    fn t() -> TypeTable {
        TypeTable::default()
    }

    fn fold(ft: &FieldType, writes: &[Value]) -> Option<Value> {
        let mut cur = ft.identity();
        for w in writes {
            cur = Some(ft.combine(&t(), cur, w.clone()).unwrap());
        }
        cur
    }

    fn identity_is_neutral(ft: &FieldType, writes: &[Value]) {
        if let Some(id) = ft.identity() {
            for w in writes {
                let a = ft.combine(&t(), Some(id.clone()), w.clone()).unwrap();
                let b = ft.combine(&t(), None, w.clone()).unwrap();
                assert_eq!(a, b, "{ft}");
            }
        }
    }

    fn commutativity_holds_where_declared(ft: &FieldType, writes: &[Value]) {
        let fwd = fold(ft, writes);
        let mut rev = writes.to_vec();
        rev.reverse();
        let back = fold(ft, &rev);
        if ft.commutative() {
            assert_eq!(fwd, back, "{ft} declared commutative");
        } else {
            assert_ne!(fwd, back, "{ft} declared non-commutative");
        }
    }

    fn idempotence_holds_where_declared(ft: &FieldType, writes: &[Value]) {
        let once = fold(ft, &writes[..1]);
        let twice = fold(ft, &[writes[0].clone(), writes[0].clone()]);
        if ft.idempotent() {
            assert_eq!(once, twice, "{ft} declared idempotent");
        } else {
            assert_ne!(once, twice, "{ft} declared non-idempotent");
        }
    }

    /// Every reducer field type × every algebraic law it must satisfy.
    #[rstest]
    #[case::list(FieldType::List { of: Ty::Int }, vec![json!(1), json!(2), json!([3, 4])])]
    #[case::set(FieldType::Set { of: Ty::String }, vec![json!("b"), json!("a"), json!(["c", "a"])])]
    #[case::sum(FieldType::Sum { of: NumTy::Int }, vec![json!(1), json!(2), json!(5)])]
    #[case::max(FieldType::Max { of: NumTy::Number }, vec![json!(1), json!(2.5), json!(-1)])]
    #[case::min(FieldType::Min { of: NumTy::Int }, vec![json!(3), json!(2), json!(7)])]
    #[case::last(FieldType::Last { of: Ty::String }, vec![json!("x"), json!("y"), json!("z")])]
    #[case::map_of_sums(
        FieldType::Map { key: Ty::String, inner: Box::new(FieldType::Sum { of: NumTy::Int }) },
        vec![json!({"a": 1}), json!({"b": 2}), json!({"a": 3})]
    )]
    fn reducer_laws(
        #[case] ft: FieldType,
        #[case] writes: Vec<Value>,
        #[values(identity_is_neutral, commutativity_holds_where_declared, idempotence_holds_where_declared)]
        law: fn(&FieldType, &[Value]),
    ) {
        law(&ft, &writes);
    }

    #[rstest]
    #[case::list_flattens_list_writes(FieldType::List { of: Ty::Int }, vec![json!(1), json!([2, 3])], json!([1, 2, 3]))]
    #[case::set_dedups_and_sorts(FieldType::Set { of: Ty::String }, vec![json!("b"), json!(["a", "b"])], json!(["a", "b"]))]
    #[case::list_of_lists_keeps_element(FieldType::List { of: Ty::list(Ty::Int) }, vec![json!([1, 2])], json!([[1, 2]]))]
    fn list_and_set_shapes(#[case] ft: FieldType, #[case] writes: Vec<Value>, #[case] expected: Value) {
        assert_eq!(fold(&ft, &writes), Some(expected));
    }

    #[rstest]
    #[case::list_wrong_element(FieldType::List { of: Ty::Int }, None, json!("x"))]
    #[case::sum_overflow(FieldType::Sum { of: NumTy::Int }, Some(json!(i64::MAX)), json!(1))]
    fn type_errors(#[case] ft: FieldType, #[case] cur: Option<Value>, #[case] write: Value) {
        assert!(ft.combine(&t(), cur, write).is_err());
    }

    #[rstest]
    #[case::list_number_accepts_int(FieldType::List { of: Ty::Number }, Ty::Int, true)]
    #[case::list_number_accepts_list_of_int(FieldType::List { of: Ty::Number }, Ty::list(Ty::Int), true)]
    #[case::list_number_rejects_string(FieldType::List { of: Ty::Number }, Ty::String, false)]
    #[case::last_int_rejects_number(FieldType::Last { of: Ty::Int }, Ty::Number, false)]
    #[case::last_int_accepts_json(FieldType::Last { of: Ty::Int }, Ty::Json, true)]
    fn static_accepts(#[case] ft: FieldType, #[case] ty: Ty, #[case] expected: bool) {
        assert_eq!(ft.accepts(&t(), &ty), expected);
    }
}
