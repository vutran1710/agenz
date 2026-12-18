//! The short-name rule: every name an author declares is `snake_case` (types
//! PascalCase), at most 3 words and 24 characters. The agent `name`, model and
//! gateway names, `$context` keys, environment variables and literal case values
//! are not declared names and are left alone.

use agenz_model::ids::{name_problem, type_name_problem};
use agenz_model::{DiagCode, TypeDef, TypeTable};

use crate::diags::{Diags, join};
use crate::yaml::{Node, NodeKind};

/// Reports `InvalidName` for every declared name that breaks the rule.
pub(crate) fn check_names(root: &Node, types: &TypeTable, d: &mut Diags) {
    let keys = |key: &str| root.get(key).and_then(Node::as_map).unwrap_or(&[]);

    for (name, span, def) in keys("types") {
        let path = join("types", name);
        if let Some(p) = type_name_problem(name) {
            d.push(DiagCode::InvalidName, &path, Some(*span), format!("type `{name}` {p}"));
            continue;
        }
        let at = |n: &str| def.key_span(n).or(Some(def.span));
        match types.defs.get(name) {
            Some(TypeDef::Record(r)) => {
                for f in r.fields.keys() {
                    name_at(d, "field", f, &join(&path, f), at(f));
                }
            }
            Some(TypeDef::Sum(s)) => {
                for (v, payload) in &s.variants {
                    let vpath = join(&path, v);
                    name_at(d, "choice", v, &vpath, at(v));
                    for f in payload.iter().flat_map(|r| r.fields.keys()) {
                        name_at(d, "field", f, &join(&vpath, f), at(v));
                    }
                }
            }
            None => {}
        }
    }
    for (what, key) in [("state field", "state"), ("tool", "tools"), ("person", "ask")] {
        for (name, span, _) in keys(key) {
            name_at(d, what, name, &join(key, name), Some(*span));
        }
    }
    for (name, span, step) in keys("steps") {
        let path = join("steps", name);
        name_at(d, "step", name, &path, Some(*span));
        if let Some(save) = step.get("save")
            && let NodeKind::Str(s) = &save.kind
        {
            name_at(d, "`save:` field", s, &join(&path, "save"), Some(save.span));
        }
        if is_classifier(step)
            && let Some(cases) = step.get("next").and_then(Node::as_map)
        {
            for (c, span, _) in cases.iter().filter(|(c, ..)| c != "_") {
                name_at(d, "category", c, &join(&join(&path, "next"), c), Some(*span));
            }
        }
    }
}

/// A step whose `next:` keys are declared category names, not literal values.
fn is_classifier(step: &Node) -> bool {
    step.get("classify").is_some() || step.get("type").and_then(Node::as_str) == Some("classify")
}

fn name_at(d: &mut Diags, what: &str, name: &str, path: &str, span: Option<agenz_model::Span>) {
    if let Some(p) = name_problem(name) {
        d.push(DiagCode::InvalidName, path, span, format!("{what} `{name}` {p}"));
    }
}
