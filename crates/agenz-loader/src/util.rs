//! Small helpers for reading YAML nodes and reporting problems.

use agenz_model::{DiagCode, Dur, Span, Ty, TypeDef, TypeTable};

use crate::diags::{Diags, join};
use crate::yaml::{Node, NodeKind};

/// Check that a mapping has only known keys; report the rest as `Parse`, with a "did
/// you mean".
pub(crate) fn known_keys(node: &Node, path: &str, keys: &[&str], d: &mut Diags) {
    if let Some(entries) = node.as_map() {
        for (k, span, _) in entries {
            if !keys.contains(&k.as_str()) {
                d.push(
                    DiagCode::Parse,
                    &join(path, k),
                    Some(*span),
                    format!("unknown key `{k}`{}", did_you_mean(k, keys)),
                );
            }
        }
    }
}

/// ` (did you mean `x`?)` when a candidate is close to `k`, else empty.
pub fn did_you_mean<S: AsRef<str>>(k: &str, candidates: &[S]) -> String {
    closest(k, candidates).map(|c| format!(" (did you mean `{c}`?)")).unwrap_or_default()
}

pub(crate) fn closest<'a, S: AsRef<str>>(k: &str, candidates: &'a [S]) -> Option<&'a str> {
    let limit = if k.chars().count() <= 3 { 1 } else { 2 };
    candidates
        .iter()
        .map(AsRef::as_ref)
        .filter(|c| *c != k && edit_distance(k, c) <= limit)
        .min_by_key(|c| edit_distance(k, c))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

pub(crate) fn expect_map<'n>(node: &'n Node, path: &str, d: &mut Diags) -> Option<&'n [(String, Span, Node)]> {
    match node.as_map() {
        Some(m) => Some(m),
        None => {
            d.at(DiagCode::Parse, path, node, format!("expected a mapping, found {}", node.kind_name()));
            None
        }
    }
}

pub(crate) fn get_str(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<String> {
    let v = node.get(key)?;
    match &v.kind {
        NodeKind::Str(s) => Some(s.clone()),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be text, found {}", v.kind_name()));
            None
        }
    }
}

pub(crate) fn get_u32(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<u32> {
    let v = node.get(key)?;
    match &v.kind {
        NodeKind::Int(i) if *i >= 0 && *i <= u32::MAX as i64 => Some(*i as u32),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be a whole number, 0 or more"));
            None
        }
    }
}

/// A yes/no value: `true`/`false`, or the words `yes`/`no` (strings in YAML 1.2).
pub(crate) fn yes_no(v: &Node) -> Option<bool> {
    match &v.kind {
        NodeKind::Bool(b) => Some(*b),
        NodeKind::Str(s) if s == "yes" => Some(true),
        NodeKind::Str(s) if s == "no" => Some(false),
        _ => None,
    }
}

pub(crate) fn get_f64(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<f64> {
    let v = node.get(key)?;
    match v.kind {
        NodeKind::Int(i) => Some(i as f64),
        NodeKind::Float(f) => Some(f),
        _ => {
            d.at(DiagCode::Parse, &join(path, key), v, format!("`{key}` must be a number"));
            None
        }
    }
}

pub(crate) fn dur(v: &Node, path: &str, d: &mut Diags) -> Option<Dur> {
    let text = v.scalar_text().unwrap_or_default();
    match Dur::parse(&text) {
        Ok(x) => Some(x),
        Err(e) => {
            d.at(DiagCode::Parse, path, v, format!("invalid duration `{text}`: {e} (write 500ms, 30s, 5m, 2h or 7d)"));
            None
        }
    }
}

pub(crate) fn get_dur(node: &Node, key: &str, path: &str, d: &mut Diags) -> Option<Dur> {
    let v = node.get(key)?;
    dur(v, &join(path, key), d)
}

/// A name, or a list of names: `tools: [a, b]`, `ask: admin`.
pub(crate) fn names(node: &Node, path: &str, what: &str, d: &mut Diags) -> Option<Vec<(String, Span)>> {
    match &node.kind {
        NodeKind::Str(s) => Some(vec![(s.clone(), node.span)]),
        NodeKind::Seq(items) => {
            let mut out = vec![];
            for (i, it) in items.iter().enumerate() {
                match it.as_str() {
                    Some(s) => out.push((s.to_string(), it.span)),
                    None => d.at(DiagCode::Parse, &format!("{path}[{i}]"), it, format!("expected {what}")),
                }
            }
            Some(out)
        }
        _ => {
            d.at(DiagCode::Parse, path, node, format!("expected {what}, or a list of them"));
            None
        }
    }
}

/// `{ person: words }`: who is asked or told, each with their own text (`ask:`, `say:`,
/// `confirm:`). Anything else is reported at `path` with `wrong`, the message that shows
/// the map form.
pub(crate) fn person_words<'n>(
    node: &'n Node,
    path: &str,
    code: DiagCode,
    wrong: &str,
    d: &mut Diags,
) -> Option<Vec<(String, Span, &'n Node)>> {
    let NodeKind::Map(entries) = &node.kind else {
        d.at(code, path, node, wrong);
        return None;
    };
    if entries.is_empty() {
        d.at(code, path, node, wrong);
        return None;
    }
    let mut out = vec![];
    for (k, span, v) in entries {
        if v.as_str().is_none() {
            d.at(DiagCode::Parse, &join(path, k), v, format!("`{k}`'s words are text (they may use `{{{{ }}}}`)"));
            return None;
        }
        out.push((k.clone(), *span, v));
    }
    Some(out)
}

/// The map form shown in messages: `ask: { editor: "…" }` for the person written.
pub(crate) fn map_form(key: &str, node: &Node) -> String {
    let who = match &node.kind {
        NodeKind::Str(s) if !s.is_empty() => s.clone(),
        NodeKind::Seq(items) => items.first().and_then(Node::as_str).unwrap_or("person").to_string(),
        NodeKind::Map(entries) => entries.first().map(|(k, _, _)| k.clone()).unwrap_or_else(|| "person".into()),
        _ => "person".to_string(),
    };
    format!("`{key}: {{ {who}: \"…\" }}`")
}

/// A type as the spec's words: `text`, `number`, `yes/no`, `list of T`, `T?`, a name.
pub(crate) fn word(t: &Ty) -> String {
    match t {
        Ty::Bool => "yes/no".into(),
        Ty::Int | Ty::Number => "number".into(),
        Ty::String => "text".into(),
        Ty::Json => "any value".into(),
        Ty::Null => "nothing".into(),
        Ty::Optional(t) => format!("{}?", word(t)),
        Ty::List(t) => format!("list of {}", word(t)),
        Ty::Map(_, v) => format!("map of {}", word(v)),
        Ty::Record(r) => {
            let fields: Vec<String> = r.fields.iter().map(|(k, v)| format!("{k}: {}", word(v))).collect();
            format!("{{ {} }}", fields.join(", "))
        }
        Ty::Named(n) => n.clone(),
        Ty::OrCustom(t) => format!("{} or other", word(t)),
        Ty::Result(t) => word(t),
    }
}

/// The kind of value a type holds, for comparing run outputs: `None` for values whose
/// shape is only known at run time.
pub(crate) fn shape(types: &TypeTable, t: &Ty) -> Option<&'static str> {
    match t.strip_optional() {
        Ty::Bool => Some("yes/no"),
        Ty::Int | Ty::Number => Some("number"),
        Ty::String => Some("text"),
        Ty::List(_) => Some("list"),
        Ty::Record(_) | Ty::Map(..) => Some("record"),
        Ty::OrCustom(_) => Some("choice"),
        Ty::Named(n) => match types.get(n) {
            Some(TypeDef::Record(_)) => Some("record"),
            Some(TypeDef::Sum(_)) => Some("choice"),
            None => None,
        },
        Ty::Json | Ty::Null | Ty::Optional(_) | Ty::Result(_) => None,
    }
}
