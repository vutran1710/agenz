//! State writes.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One write to a state field, applied through the field's reducer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Write {
    pub field: String,
    pub value: Value,
    /// The value's `_meta`; `None` reads as confidence 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<crate::meta::Meta>,
}

impl Write {
    pub fn new(field: impl Into<String>, value: Value) -> Self {
        Write { field: field.into(), value, meta: None }
    }
    pub fn with_meta(field: impl Into<String>, value: Value, meta: crate::meta::Meta) -> Self {
        Write { field: field.into(), value, meta: Some(meta) }
    }
}

/// What a `custom` step's handler returns.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct StatePatch {
    pub writes: Vec<Write>,
}

impl StatePatch {
    /// Build a patch from a `{ field: value }` object (the binding-friendly form).
    pub fn from_object(obj: serde_json::Map<String, Value>) -> Self {
        StatePatch { writes: obj.into_iter().map(|(k, v)| Write::new(k, v)).collect() }
    }

    /// Accept either `{ field: value, ... }` or `{ "writes": [{field, value}] }` or a list
    /// of `{field, value}`.
    pub fn from_value(v: Value) -> Result<Self, String> {
        match v {
            Value::Null => Ok(StatePatch::default()),
            Value::Array(items) => serde_json::from_value(Value::Array(items))
                .map(|writes| StatePatch { writes })
                .map_err(|e| format!("invalid state patch: {e}")),
            Value::Object(o) => {
                if o.len() == 1
                    && let Some(Value::Array(_)) = o.get("writes")
                {
                    return serde_json::from_value(Value::Object(o)).map_err(|e| format!("invalid state patch: {e}"));
                }
                Ok(StatePatch::from_object(o))
            }
            other => Err(format!("a state patch must be an object, found {}", crate::json::kind_name(&other))),
        }
    }
}
