//! Metadata carried beside every value: `$x._meta`. Never part of the value itself.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::program::{ExprId, ValueExpr};

/// A value's metadata: `confidence` (always present, 0 to 1) and any other fields a
/// step's `meta:` or a tool's `_meta` added.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub confidence: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Meta {
    fn default() -> Self {
        Meta::certain()
    }
}

impl Meta {
    /// Confidence 1: the run's input, a person's answer, a value nothing doubted.
    pub fn certain() -> Meta {
        Meta::with_confidence(1.0)
    }
    /// Confidence 0: an empty result (a skipped step, a branch read empty).
    pub fn empty() -> Meta {
        Meta::with_confidence(0.0)
    }
    pub fn with_confidence(c: f64) -> Meta {
        Meta { confidence: c, extra: Map::new() }
    }
    /// As `$x._meta` reads it: an object with `confidence` first.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("confidence".into(), Value::from(self.confidence));
        for (k, v) in &self.extra {
            if k != "confidence" {
                m.insert(k.clone(), v.clone());
            }
        }
        Value::Object(m)
    }
}

/// Take a top-level `_meta` off a tool's or handler's result, as that value's metadata.
/// A missing `confidence` means 1.
pub fn lift_meta(v: &mut Value) -> Result<Option<Meta>, String> {
    let Value::Object(o) = v else { return Ok(None) };
    let Some(raw) = o.remove("_meta") else { return Ok(None) };
    let Value::Object(mut m) = raw else { return Err("`_meta` must be an object".into()) };
    let confidence = match m.remove("confidence") {
        None => 1.0,
        Some(c) => match c.as_f64() {
            Some(n) if (0.0..=1.0).contains(&n) => n,
            _ => return Err(format!("`_meta.confidence` must be a number from 0 to 1, got {c}")),
        },
    };
    Ok(Some(Meta { confidence, extra: m }))
}

/// How a step combines its own rating with the confidence of the values it read.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Combine {
    #[default]
    Min,
    Max,
    Avg,
    /// A number written in the file.
    Fixed(f64),
    /// A CEL expression giving a number from 0 to 1.
    Expr(ExprId),
}

/// A step's `meta:`: how confidence combines, and fields added to its result's `_meta`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct MetaSpec {
    #[serde(default)]
    pub confidence: Combine,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, ValueExpr>,
}

impl MetaSpec {
    pub fn is_default(&self) -> bool {
        self.confidence == Combine::Min && self.extra.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::lifted(json!({"a": 1, "_meta": {"confidence": 0.4, "source": "crm"}}), json!({"a": 1}), Ok(Some(json!({"confidence": 0.4, "source": "crm"}))))]
    #[case::none(json!({"a": 1}), json!({"a": 1}), Ok(None))]
    #[case::text(json!("text"), json!("text"), Ok(None))]
    #[case::empty_meta(json!({"_meta": {}}), json!({}), Ok(Some(json!({"confidence": 1.0}))))]
    #[case::not_an_object(json!({"_meta": 3}), json!({}), Err("must be an object"))]
    #[case::out_of_range(json!({"_meta": {"confidence": 1.5}}), json!({}), Err("from 0 to 1"))]
    #[case::not_a_number(json!({"_meta": {"confidence": "high"}}), json!({}), Err("from 0 to 1"))]
    fn lift_meta_cases(#[case] mut v: Value, #[case] rest: Value, #[case] want: Result<Option<Value>, &str>) {
        match (lift_meta(&mut v), want) {
            (Ok(got), Ok(w)) => {
                assert_eq!(got.map(|m| m.to_value()), w);
                assert_eq!(v, rest);
            }
            (Err(e), Err(w)) => assert!(e.contains(w), "{e}"),
            (got, w) => panic!("got {got:?}, want {w:?}"),
        }
    }

    #[test]
    fn meta_serde() {
        let mut m = Meta::with_confidence(0.8);
        m.extra.insert("source".into(), json!("crm"));
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v, json!({"confidence": 0.8, "source": "crm"}));
        assert_eq!(serde_json::from_value::<Meta>(v).unwrap(), m);
    }
}
