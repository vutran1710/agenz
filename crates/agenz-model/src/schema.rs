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
///
/// A type name at the root is rendered as its definition, not as a bare `$ref`: a tool's
/// input or a structured output is then an object schema at the top, which model APIs
/// expect. `$defs` holds the types the root refers to (the root's own type only when it
/// is recursive).
pub fn schema_for(types: &TypeTable, ty: &Ty, mode: SchemaMode) -> Value {
    let mut refs = IndexSet::new();
    let named = match ty {
        Ty::Named(n) => types.get(n),
        _ => None,
    };
    let root = match named {
        Some(def) => {
            collect_def_refs(types, def, &mut refs);
            render_def(def, mode)
        }
        None => {
            collect_refs(types, ty, &mut refs);
            render(ty, mode)
        }
    };
    let mut root = match root {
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

/// The declared types a definition's fields refer to.
fn collect_def_refs(types: &TypeTable, def: &TypeDef, out: &mut IndexSet<String>) {
    match def {
        TypeDef::Record(r) => r.fields.values().for_each(|t| collect_refs(types, t, out)),
        TypeDef::Sum(s) => {
            s.variants.values().flatten().for_each(|r| r.fields.values().for_each(|t| collect_refs(types, t, out)))
        }
    }
}

fn collect_refs(types: &TypeTable, ty: &Ty, out: &mut IndexSet<String>) {
    match ty {
        Ty::Named(n) => {
            if out.insert(n.clone())
                && let Some(def) = types.get(n)
            {
                collect_def_refs(types, def, out);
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
            {"type": "object", "properties": {"other": {"type": "string"}}, "required": ["other"], "additionalProperties": false}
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

    fn rec(fields: &[(&str, Ty)]) -> RecordTy {
        RecordTy { fields: fields.iter().map(|(k, t)| (k.to_string(), t.clone())).collect() }
    }

    fn table() -> TypeTable {
        let mut defs = IndexMap::new();
        defs.insert("Lookup".to_string(), TypeDef::Record(rec(&[("order_id", Ty::String)])));
        defs.insert(
            "Decision".to_string(),
            TypeDef::Sum(SumTy {
                variants: [("approve".to_string(), None), ("reject".to_string(), Some(rec(&[("reason", Ty::String)])))]
                    .into_iter()
                    .collect(),
            }),
        );
        defs.insert(
            "Refund".to_string(),
            TypeDef::Record(rec(&[("lookup", Ty::Named("Lookup".into())), ("amount", Ty::Number)])),
        );
        defs.insert(
            "Node".to_string(),
            TypeDef::Record(rec(&[("name", Ty::String), ("children", Ty::List(Box::new(Ty::Named("Node".into()))))])),
        );
        TypeTable { defs }
    }

    /// A type name at the root is rendered as its definition, so a tool's input or a
    /// structured output is an object schema at the top (model APIs expect one), not a
    /// bare `$ref`. `$defs` keeps only the types it refers to, itself if it is recursive.
    #[rstest]
    #[case::record(
        "Lookup",
        json!({"type": "object", "properties": {"order_id": {"type": "string"}}, "required": ["order_id"], "additionalProperties": false}),
        json!(null)
    )]
    #[case::choices(
        "Decision",
        json!({"anyOf": [
            {"type": "string", "enum": ["approve"]},
            {"type": "object", "properties": {"reject": {"type": "object", "properties": {"reason": {"type": "string"}}, "required": ["reason"], "additionalProperties": false}}, "required": ["reject"], "additionalProperties": false}
        ]}),
        json!(null)
    )]
    #[case::refers_to_another(
        "Refund",
        json!({"type": "object", "properties": {"lookup": {"$ref": "#/$defs/Lookup"}, "amount": {"type": "number"}}, "required": ["lookup", "amount"], "additionalProperties": false}),
        json!(["Lookup"])
    )]
    #[case::recursive(
        "Node",
        json!({"type": "object", "properties": {"name": {"type": "string"}, "children": {"type": "array", "items": {"$ref": "#/$defs/Node"}}}, "required": ["name", "children"], "additionalProperties": false}),
        json!(["Node"])
    )]
    fn a_named_root_is_its_definition(#[case] name: &str, #[case] root: Value, #[case] defs: Value) {
        let mut s = schema_for(&table(), &Ty::Named(name.into()), SchemaMode::Standard);
        let got_defs = s.as_object_mut().unwrap().remove("$defs");
        assert_eq!(s, root);
        let names = got_defs.map(|d| Value::from(d.as_object().unwrap().keys().cloned().collect::<Vec<_>>()));
        assert_eq!(names.unwrap_or(Value::Null), defs);
    }

    /// Inside a schema, declared types stay references into `$defs`.
    #[test]
    fn named_types_inside_stay_references() {
        let s = schema_for(&table(), &Ty::List(Box::new(Ty::Named("Lookup".into()))), SchemaMode::Standard);
        assert_eq!(s["items"], json!({"$ref": "#/$defs/Lookup"}));
        assert_eq!(s["$defs"]["Lookup"]["type"], "object");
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
