//! Canonical JSON and small value helpers.

use std::cmp::Ordering;

use serde_json::{Map, Number, Value};

/// Normalize a number: integral floats within `i64` range become integers.
pub fn normalize_number(n: &Number) -> Number {
    if n.is_i64() || n.is_u64() {
        return n.clone();
    }
    if let Some(f) = n.as_f64()
        && f.fract() == 0.0
        && f >= i64::MIN as f64
        && f <= i64::MAX as f64
    {
        return Number::from(f as i64);
    }
    n.clone()
}

/// Canonical form: object keys sorted, numbers normalized. Arrays keep their order.
pub fn canonical(v: &Value) -> Value {
    match v {
        Value::Number(n) => Value::Number(normalize_number(n)),
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let mut m = Map::new();
            for k in keys {
                m.insert(k.clone(), canonical(&o[k]));
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

/// Canonical JSON text: sorted keys, normalized numbers, no whitespace.
pub fn canonical_string(v: &Value) -> String {
    let c = canonical(v);
    let mut out = String::new();
    write_canonical(&c, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_canonical(&o[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

/// Equality under canonical JSON (`1 == 1.0`, key order ignored).
pub fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => num_cmp(x, y) == Some(Ordering::Equal),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

/// Compare two JSON numbers numerically.
pub fn num_cmp(a: &Number, b: &Number) -> Option<Ordering> {
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        return Some(x.cmp(&y));
    }
    if let (Some(x), Some(y)) = (a.as_u64(), b.as_u64()) {
        return Some(x.cmp(&y));
    }
    a.as_f64()?.partial_cmp(&b.as_f64()?)
}

/// A total order on canonical JSON texts, used for the canonical order of `set<T>`.
pub fn canonical_cmp(a: &Value, b: &Value) -> Ordering {
    canonical_string(a).cmp(&canonical_string(b))
}

/// Short human-readable name of a JSON value's kind.
pub fn kind_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_i64() || n.is_u64() => "int",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
    }
}

/// Compact JSON text (no whitespace), keys in insertion order.
pub fn compact(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::json;

    #[test]
    fn canonical_sorts_and_normalizes() {
        let v = json!({"b": 1.0, "a": [2.5, 3.0]});
        assert_eq!(canonical_string(&v), r#"{"a":[2.5,3],"b":1}"#);
    }

    #[rstest]
    #[case::int_vs_float(json!(1), json!(1.0), true)]
    #[case::object_key_order_and_number_repr(json!({"a": 1, "b": 2}), json!({"b": 2.0, "a": 1}), true)]
    #[case::array_order_matters(json!([1, 2]), json!([2, 1]), false)]
    fn eq_numbers(#[case] a: Value, #[case] b: Value, #[case] expected: bool) {
        assert_eq!(json_eq(&a, &b), expected);
    }
}
