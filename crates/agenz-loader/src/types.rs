//! Type declarations, value types and state field types.

use std::collections::{HashMap, HashSet};

use agenz_model::{DiagCode, FieldType, NumTy, RecordTy, Span, SumTy, Ty, TypeDef, TypeTable};
use indexmap::IndexMap;

use crate::diags::{Diags, join};
use crate::typesyn::{TypeExpr, Variant, parse_sum, parse_type};
use crate::yaml::{Node, NodeKind};

const SCALARS: &[&str] = &["bool", "int", "number", "string", "json"];
const REDUCERS: &[&str] = &["list", "set", "sum", "max", "min", "last", "map"];

/// Whether `name` is a built-in type or reducer name.
pub(crate) fn is_builtin(name: &str) -> bool {
    SCALARS.contains(&name) || REDUCERS.contains(&name)
}

/// A type position in YAML: a string in type syntax or a mapping (inline record).
pub(crate) fn node_type_expr(node: &Node) -> Result<TypeExpr, String> {
    match &node.kind {
        NodeKind::Str(s) => parse_type(s),
        NodeKind::Map(entries) => {
            let mut fields = vec![];
            for (k, _, v) in entries {
                fields.push((k.clone(), node_type_expr(v)?));
            }
            Ok(TypeExpr::Record(fields))
        }
        _ => Err(format!("expected a type, found {}", node.kind_name())),
    }
}

/// Resolves type expressions against the declared names.
pub(crate) struct Resolver<'t> {
    pub table: &'t TypeTable,
}

impl<'t> Resolver<'t> {
    /// Resolve a value type.
    pub fn value(&self, t: &TypeExpr) -> Result<Ty, (DiagCode, String)> {
        Ok(match t {
            TypeExpr::Name(n) => match n.as_str() {
                "bool" => Ty::Bool,
                "int" => Ty::Int,
                "number" => Ty::Number,
                "string" => Ty::String,
                "json" => Ty::Json,
                n if REDUCERS.contains(&n) => {
                    return Err((DiagCode::UnknownType, format!("`{n}` needs a type argument, e.g. `{n}<string>`")));
                }
                n if self.table.defs.contains_key(n) => Ty::Named(n.to_string()),
                n => return Err((DiagCode::UnknownType, format!("unknown type `{n}`"))),
            },
            TypeExpr::Optional(inner) => Ty::optional(self.value(inner)?),
            TypeExpr::Record(fields) => {
                let mut out = IndexMap::new();
                for (f, ft) in fields {
                    out.insert(f.clone(), self.value(ft)?);
                }
                Ty::record(out)
            }
            TypeExpr::Generic(g, args) => match (g.as_str(), args.as_slice()) {
                ("list" | "set", [a]) => Ty::list(self.value(a)?),
                ("map", [k, v]) => {
                    let k = self.key(k)?;
                    Ty::Map(Box::new(k), Box::new(self.value(v)?))
                }
                ("sum" | "max" | "min" | "last", _) => {
                    return Err((
                        DiagCode::InvalidReducer,
                        format!("`{g}<...>` is a reducer type; reducers are only allowed for state fields"),
                    ));
                }
                (g, _) if REDUCERS.contains(&g) => {
                    return Err((DiagCode::UnknownType, format!("wrong number of type arguments for `{g}`")));
                }
                (g, _) => return Err((DiagCode::UnknownType, format!("unknown generic type `{g}`"))),
            },
        })
    }

    fn key(&self, k: &TypeExpr) -> Result<Ty, (DiagCode, String)> {
        let t = self.value(k)?;
        match &t {
            Ty::String => Ok(t),
            Ty::Named(n) if self.table.sum(n).is_some_and(SumTy::unit_only) => Ok(t),
            other => Err((
                DiagCode::InvalidReducer,
                format!("map keys must be `string` or a unit-only sum type, not `{other}`"),
            )),
        }
    }

    /// Resolve a state field type (a reducer wrapping a value type).
    pub fn field(&self, t: &TypeExpr) -> Result<FieldType, (DiagCode, String)> {
        let num = |a: &TypeExpr, g: &str| -> Result<NumTy, (DiagCode, String)> {
            match self.value(a)? {
                Ty::Int => Ok(NumTy::Int),
                Ty::Number => Ok(NumTy::Number),
                other => Err((DiagCode::InvalidReducer, format!("`{g}` needs `int` or `number`, not `{other}`"))),
            }
        };
        Ok(match t {
            TypeExpr::Generic(g, args) => match (g.as_str(), args.as_slice()) {
                ("list", [a]) => FieldType::List { of: self.value(a)? },
                ("set", [a]) => FieldType::Set { of: self.value(a)? },
                ("sum", [a]) => FieldType::Sum { of: num(a, "sum")? },
                ("max", [a]) => FieldType::Max { of: num(a, "max")? },
                ("min", [a]) => FieldType::Min { of: num(a, "min")? },
                ("last", [a]) => FieldType::Last { of: self.value(a)? },
                ("map", [k, r]) => FieldType::Map { key: self.key(k)?, inner: Box::new(self.field(r)?) },
                _ => FieldType::Last { of: self.value(t)? },
            },
            other => FieldType::Last { of: self.value(other)? },
        })
    }
}

/// Parse `types:` into a type table. Reports `UnknownType`, `InvalidReducer` and
/// `Parse` problems.
pub(crate) fn declare_types(node: Option<&Node>, d: &mut Diags) -> TypeTable {
    let mut table = TypeTable::default();
    let Some(node) = node else { return table };
    let Some(entries) = node.as_map() else {
        d.at(DiagCode::Parse, "types", node, format!("`types` must be a mapping, found {}", node.kind_name()));
        return table;
    };

    enum Raw {
        Record(Vec<(String, TypeExpr)>),
        Sum(Vec<Variant>),
    }
    let mut raws: Vec<(String, Span, &Node, Raw)> = vec![];
    for (name, kspan, v) in entries {
        let path = join("types", name);
        if !agenz_model::ids::is_ident(name) {
            d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{name}` is not a valid type name"));
            continue;
        }
        if is_builtin(name) {
            d.push(DiagCode::ReservedName, &path, Some(*kspan), format!("`{name}` is a built-in type name"));
            continue;
        }
        let raw = match &v.kind {
            NodeKind::Map(_) => match node_type_expr(v) {
                Ok(TypeExpr::Record(f)) => Raw::Record(f),
                Ok(_) => unreachable!("mappings are records"),
                Err(e) => {
                    d.at(DiagCode::Parse, &path, v, e);
                    continue;
                }
            },
            NodeKind::Str(s) if s.trim_start().starts_with('{') => match parse_type(s) {
                Ok(TypeExpr::Record(f)) => Raw::Record(f),
                Ok(_) => {
                    d.at(DiagCode::Parse, &path, v, "expected a record `{ field: type, ... }`");
                    continue;
                }
                Err(e) => {
                    d.at(DiagCode::Parse, &path, v, e);
                    continue;
                }
            },
            NodeKind::Str(s) if s.contains('|') => match parse_sum(s) {
                Ok(vs) => Raw::Sum(vs),
                Err(e) => {
                    d.at(DiagCode::Parse, &path, v, e);
                    continue;
                }
            },
            _ => {
                d.at(
                    DiagCode::Parse,
                    &path,
                    v,
                    "a declared type is a record `{ field: type }` or a sum `A | B { field: type }`",
                );
                continue;
            }
        };
        raws.push((name.clone(), *kspan, v, raw));
    }

    // Declare every name first so types may refer to each other in any order.
    for (name, _, _, raw) in &raws {
        let def = match raw {
            Raw::Record(_) => TypeDef::Record(RecordTy::default()),
            Raw::Sum(vs) => TypeDef::Sum(SumTy {
                variants: vs
                    .iter()
                    .map(|v| (v.name.clone(), v.payload.as_ref().map(|_| RecordTy::default())))
                    .collect(),
            }),
        };
        table.defs.insert(name.clone(), def);
    }
    let mut resolved: IndexMap<String, TypeDef> = IndexMap::new();
    {
        let r = Resolver { table: &table };
        for (name, _, node, raw) in &raws {
            let path = join("types", name);
            let mut fields_of = |fields: &[(String, TypeExpr)], vpath: &str| -> Option<RecordTy> {
                let mut out = IndexMap::new();
                let mut ok = true;
                for (f, t) in fields {
                    match r.value(t) {
                        Ok(ty) => {
                            out.insert(f.clone(), ty);
                        }
                        Err((code, msg)) => {
                            d.at(code, &join(vpath, f), node, msg);
                            ok = false;
                        }
                    }
                }
                ok.then_some(RecordTy { fields: out })
            };
            let def = match raw {
                Raw::Record(fields) => fields_of(fields, &path).map(TypeDef::Record),
                Raw::Sum(vs) => {
                    let mut variants = IndexMap::new();
                    let mut ok = true;
                    for v in vs {
                        let payload = match &v.payload {
                            None => None,
                            Some(f) => match fields_of(f, &join(&path, &v.name)) {
                                Some(rec) => Some(rec),
                                None => {
                                    ok = false;
                                    None
                                }
                            },
                        };
                        variants.insert(v.name.clone(), payload);
                    }
                    ok.then_some(TypeDef::Sum(SumTy { variants }))
                }
            };
            if let Some(def) = def {
                resolved.insert(name.clone(), def);
            }
        }
    }
    for (name, def) in resolved {
        table.defs.insert(name, def);
    }
    check_recursion(&table, &raws.iter().map(|(n, s, _, _)| (n.clone(), *s)).collect(), d);
    table
}

/// Declared types may not contain themselves without indirection through a list, map
/// or optional.
fn check_recursion(table: &TypeTable, spans: &HashMap<String, Span>, d: &mut Diags) {
    fn direct(t: &Ty, out: &mut Vec<String>) {
        match t {
            Ty::Named(n) => out.push(n.clone()),
            Ty::Record(r) => r.fields.values().for_each(|f| direct(f, out)),
            _ => {}
        }
    }
    let mut edges: HashMap<&str, Vec<String>> = HashMap::new();
    for (name, def) in &table.defs {
        let mut out = vec![];
        match def {
            TypeDef::Record(r) => r.fields.values().for_each(|f| direct(f, &mut out)),
            TypeDef::Sum(s) => {
                s.variants.values().flatten().for_each(|r| r.fields.values().for_each(|f| direct(f, &mut out)))
            }
        }
        edges.insert(name, out);
    }
    let mut reported: HashSet<String> = HashSet::new();
    for start in table.defs.keys() {
        // DFS from `start` looking for a path back to `start`.
        let mut stack: Vec<&str> =
            edges.get(start.as_str()).map(|v| v.iter().map(String::as_str).collect()).unwrap_or_default();
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some(n) = stack.pop() {
            if n == start {
                if reported.insert(start.clone()) {
                    d.push(
                        DiagCode::UnknownType,
                        &join("types", start),
                        spans.get(start).copied(),
                        format!(
                            "type `{start}` contains itself; recursion must go through `list`, `set`, `map` or `?`"
                        ),
                    );
                }
                break;
            }
            if seen.insert(n) {
                if let Some(next) = edges.get(n) {
                    stack.extend(next.iter().map(String::as_str));
                }
            }
        }
    }
}

/// Resolve a record-shaped position (`inputs`, `outputs`, tool inputs): a mapping or a
/// `{ ... }` string.
pub(crate) fn record_fields(node: &Node, path: &str, r: &Resolver, d: &mut Diags) -> Option<IndexMap<String, Ty>> {
    let te = match node_type_expr(node) {
        Ok(t) => t,
        Err(e) => {
            d.at(DiagCode::Parse, path, node, e);
            return None;
        }
    };
    let TypeExpr::Record(fields) = te else {
        d.at(DiagCode::Parse, path, node, "expected a mapping of names to types");
        return None;
    };
    let mut out = IndexMap::new();
    let mut ok = true;
    for (f, t) in fields {
        if !agenz_model::ids::is_ident(&f) {
            d.at(DiagCode::Parse, &join(path, &f), node, format!("`{f}` is not a valid name"));
            ok = false;
            continue;
        }
        match r.value(&t) {
            Ok(ty) => {
                out.insert(f, ty);
            }
            Err((code, msg)) => {
                let n = node.get(&f).unwrap_or(node);
                d.at(code, &join(path, &f), n, msg);
                ok = false;
            }
        }
    }
    ok.then_some(out)
}

/// Resolve any value type position.
pub(crate) fn value_type(node: &Node, path: &str, r: &Resolver, d: &mut Diags) -> Option<Ty> {
    match node_type_expr(node) {
        Ok(t) => match r.value(&t) {
            Ok(ty) => Some(ty),
            Err((code, msg)) => {
                d.at(code, path, node, msg);
                None
            }
        },
        Err(e) => {
            d.at(DiagCode::Parse, path, node, e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse;
    use rstest::{fixture, rstest};

    fn load(src: &str) -> (TypeTable, Vec<agenz_model::Diagnostic>) {
        let n = parse(src).unwrap();
        let mut d = Diags::new(src);
        let t = declare_types(n.get("types"), &mut d);
        (t, d.items)
    }

    #[test]
    fn declares_records_and_sums() {
        let (t, ds) = load(
            "types:\n  Message: { role: string, text: string }\n  Route: billing | tech | other\n  Decision: |\n    | Approve\n    | Reject { reason: string }\n  Doc: { title: string, refs: list<Doc>, parent: Doc? }\n",
        );
        assert!(ds.is_empty(), "{ds:?}");
        assert!(t.sum("Route").unwrap().unit_only());
        assert!(!t.sum("Decision").unwrap().unit_only());
        assert_eq!(t.record("Doc").unwrap().fields["refs"], Ty::list(Ty::Named("Doc".into())));
    }

    #[test]
    fn reports_bad_types() {
        let (_, ds) = load("types:\n  A: { b: B }\n  B: { a: A }\n  C: { x: Nope }\n  D:\n    m: map<int, string>\n");
        let codes: Vec<_> = ds.iter().map(|d| d.code).collect();
        assert!(codes.contains(&DiagCode::UnknownType));
        assert!(codes.contains(&DiagCode::InvalidReducer));
        assert_eq!(codes.iter().filter(|c| **c == DiagCode::UnknownType).count(), 3, "{ds:?}");
    }

    #[fixture]
    fn route_table() -> TypeTable {
        load("types:\n  Route: a | b\n").0
    }

    fn field(table: &TypeTable, src: &str) -> Result<FieldType, (DiagCode, String)> {
        Resolver { table }.field(&parse_type(src).unwrap())
    }

    #[rstest]
    #[case::plain_type_is_last("string", FieldType::Last { of: Ty::String })]
    #[case::sum_of_int("sum<int>", FieldType::Sum { of: NumTy::Int })]
    fn field_types(route_table: TypeTable, #[case] src: &str, #[case] expected: FieldType) {
        assert_eq!(field(&route_table, src).unwrap(), expected);
    }

    #[rstest]
    fn map_field_type_with_sum_keys(route_table: TypeTable) {
        assert!(matches!(field(&route_table, "map<Route, sum<number>>").unwrap(), FieldType::Map { .. }));
    }

    #[rstest]
    #[case::sum_of_string("sum<string>")]
    #[case::map_with_int_key("map<int, list<string>>")]
    fn invalid_reducers(route_table: TypeTable, #[case] src: &str) {
        assert_eq!(field(&route_table, src).unwrap_err().0, DiagCode::InvalidReducer);
    }
}
