//! JSON Schema (2020-12) rendering of value types.
//!
//! Used for answer schemas of `ask(...)`, agent input/output schemas served by the
//! server, tool parameter schemas and structured-output `response_format`s.

use indexmap::IndexSet;
use serde_json::{Map, Value, json};

use crate::types::{RecordTy, SumTy, Ty, TypeDef, TypeTable};

/// How strict the schema must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaMode {
    /// Optional fields are omitted from `required`.
    Standard,
    /// For LLM structured output: every property is required, optional ones are
    /// nullable, and every object has `additionalProperties: false`.
    Strict,
}

/// Render the schema of `ty`, with every referenced declared type under `$defs`.
pub fn schema_for(types: &TypeTable, ty: &Ty, mode: SchemaMode) -> Value {
    let mut refs = IndexSet::new();
    collect_refs(types, ty, &mut refs);
    let mut root = match render(ty, mode) {
        Value::Object(m) => m,
        other => {
            let mut m = Map::new();
            m.insert("allOf".into(), json!([other]));
            m
        }
    };
    if !refs.is_empty() {
        let mut defs = Map::new();
        for name in refs {
            if let Some(def) = types.get(&name) {
                defs.insert(name.clone(), render_def(def, mode));
            }
        }
        root.insert("$defs".into(), Value::Object(defs));
    }
    Value::Object(root)
}

/// Render a record (e.g. agent inputs) as an object schema.
pub fn record_schema(types: &TypeTable, rec: &RecordTy, mode: SchemaMode) -> Value {
    schema_for(types, &Ty::Record(std::sync::Arc::new(rec.clone())), mode)
}

fn collect_refs(types: &TypeTable, ty: &Ty, out: &mut IndexSet<String>) {
    match ty {
        Ty::Named(n) => {
            if out.insert(n.clone()) {
                match types.get(n) {
                    Some(TypeDef::Record(r)) => r.fields.values().for_each(|t| collect_refs(types, t, out)),
                    Some(TypeDef::Sum(s)) => s
                        .variants
                        .values()
                        .flatten()
                        .for_each(|r| r.fields.values().for_each(|t| collect_refs(types, t, out))),
                    None => {}
                }
            }
        }
        Ty::Optional(t) | Ty::List(t) | Ty::OrCustom(t) | Ty::Result(t) => collect_refs(types, t, out),
        Ty::Map(k, v) => {
            collect_refs(types, k, out);
            collect_refs(types, v, out);
        }
        Ty::Record(r) => r.fields.values().for_each(|t| collect_refs(types, t, out)),
        _ => {}
    }
}

fn render(ty: &Ty, mode: SchemaMode) -> Value {
    match ty {
        Ty::Bool => json!({"type": "boolean"}),
        Ty::Int => json!({"type": "integer"}),
        Ty::Number => json!({"type": "number"}),
        Ty::String => json!({"type": "string"}),
        Ty::Json => json!({}),
        Ty::Null => json!({"type": "null"}),
        Ty::Optional(t) => json!({"anyOf": [render(t, mode), {"type": "null"}]}),
        Ty::List(t) => json!({"type": "array", "items": render(t, mode)}),
        Ty::Map(k, v) => {
            let mut m = json!({"type": "object", "additionalProperties": render(v, mode)});
            if let Ty::Named(n) = &**k {
                m["propertyNames"] = json!({"$ref": format!("#/$defs/{n}")});
            }
            m
        }
        Ty::Record(r) => render_record(r, mode),
        Ty::Named(n) => json!({"$ref": format!("#/$defs/{n}")}),
        Ty::OrCustom(t) => json!({"anyOf": [
            render(t, mode),
            {"type": "object", "properties": {"custom": {"type": "string"}}, "required": ["custom"], "additionalProperties": false}
        ]}),
        Ty::Result(t) => json!({"oneOf": [
            {"type": "object", "properties": {"Ok": render(t, mode)}, "required": ["Ok"], "additionalProperties": false},
            {"type": "object", "properties": {"Err": {"type": "object"}}, "required": ["Err"], "additionalProperties": false}
        ]}),
    }
}

fn render_def(def: &TypeDef, mode: SchemaMode) -> Value {
    match def {
        TypeDef::Record(r) => render_record(r, mode),
        TypeDef::Sum(s) => render_sum(s, mode),
    }
}

/// Render a record as an object schema.
pub fn render_record(r: &RecordTy, mode: SchemaMode) -> Value {
    let mut props = Map::new();
    let mut required = vec![];
    for (k, t) in &r.fields {
        let optional = matches!(t, Ty::Optional(_));
        props.insert(k.clone(), render(t, mode));
        if !optional || mode == SchemaMode::Strict {
            required.push(Value::String(k.clone()));
        }
    }
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": required,
        "additionalProperties": false,
    })
}

fn render_sum(s: &SumTy, mode: SchemaMode) -> Value {
    let units: Vec<Value> =
        s.variants.iter().filter(|(_, p)| p.is_none()).map(|(k, _)| Value::String(k.clone())).collect();
    let mut alts = vec![];
    if !units.is_empty() {
        alts.push(json!({"type": "string", "enum": units}));
    }
    for (k, p) in &s.variants {
        if let Some(rec) = p {
            alts.push(json!({
                "type": "object",
                "properties": { k.clone(): render_record(rec, mode) },
                "required": [k],
                "additionalProperties": false,
            }));
        }
    }
    if alts.len() == 1 { alts.pop().expect("one") } else { json!({"anyOf": alts}) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use rstest::rstest;

    #[test]
    fn sum_schema() {
        let mut defs = IndexMap::new();
        defs.insert(
            "D".to_string(),
            TypeDef::Sum(SumTy {
                variants: [
                    ("A".to_string(), None),
                    ("B".to_string(), Some(RecordTy { fields: [("x".to_string(), Ty::Int)].into_iter().collect() })),
                ]
                .into_iter()
                .collect(),
            }),
        );
        let t = TypeTable { defs };
        let s = schema_for(&t, &Ty::Named("D".into()), SchemaMode::Standard);
        assert_eq!(s["$ref"], "#/$defs/D");
        assert_eq!(s["$defs"]["D"]["anyOf"][0]["enum"][0], "A");
        assert_eq!(s["$defs"]["D"]["anyOf"][1]["required"][0], "B");
    }

    #[rstest]
    #[case::strict_requires_all(SchemaMode::Strict, json!(["a", "b"]))]
    #[case::standard_requires_non_optional(SchemaMode::Standard, json!(["a"]))]
    fn record_required_fields(#[case] mode: SchemaMode, #[case] required: Value) {
        let r = RecordTy {
            fields: [("a".to_string(), Ty::Int), ("b".to_string(), Ty::optional(Ty::String))].into_iter().collect(),
        };
        let s = render_record(&r, mode);
        assert_eq!(s["required"], required);
    }
}
