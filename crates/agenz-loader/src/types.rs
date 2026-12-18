//! Type words (`text`, `number`, `yes/no`, `list of T`, `T?`, a name from `types:`),
//! the `types:` block, and the state words of `state:`.

use agenz_model::{DiagCode, FieldType, NumTy, RecordTy, SumTy, Ty, TypeDef, TypeTable};
use indexmap::IndexMap;

use crate::diags::{Diags, join};
use crate::util::{did_you_mean, expect_map};
use crate::yaml::{Node, NodeKind};

/// Words that cannot name a type.
const BUILTIN_WORDS: &[&str] =
    &["text", "number", "yes", "no", "list", "of", "one", "unique", "total", "highest", "lowest", "end", "other"];

/// Old or other-language spellings, with the word to write instead.
const SPELLINGS: &[(&str, &str)] = &[
    ("string", "text"),
    ("str", "text"),
    ("bool", "yes/no"),
    ("boolean", "yes/no"),
    ("int", "number"),
    ("integer", "number"),
    ("float", "number"),
    ("double", "number"),
];

/// A parsed type word, before names are resolved.
#[derive(Clone, Debug, PartialEq)]
enum Word {
    Text,
    Number,
    YesNo,
    List(Box<Word>),
    Optional(Box<Word>),
    Name(String),
}

const INLINE: &str = "inline types are not allowed here: define the shape under `types:` and use its name (for example `returns: Review`)";

/// Parse a type word. `Err` holds a message; `Ok(None)` an inline type.
fn parse_word(s: &str) -> Result<Option<Word>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("expected a type".into());
    }
    if s.starts_with('{') || s.starts_with("one of") || s.contains('[') {
        return Ok(None);
    }
    if let Some(inner) = s.strip_suffix('?') {
        return Ok(parse_word(inner)?.map(|w| Word::Optional(Box::new(w))));
    }
    if let Some(rest) = s.strip_prefix("list of ") {
        return Ok(parse_word(rest)?.map(|w| Word::List(Box::new(w))));
    }
    match s {
        "text" => Ok(Some(Word::Text)),
        "number" => Ok(Some(Word::Number)),
        "yes/no" => Ok(Some(Word::YesNo)),
        n if agenz_model::ids::is_ident(n) => Ok(Some(Word::Name(n.to_string()))),
        other => {
            Err(format!("`{other}` is not a type (write text, number, yes/no, list of T, T? or a name from `types:`)"))
        }
    }
}

fn resolve_word(w: &Word, names: &[String]) -> Result<Ty, String> {
    Ok(match w {
        Word::Text => Ty::String,
        Word::Number => Ty::Number,
        Word::YesNo => Ty::Bool,
        Word::List(t) => Ty::list(resolve_word(t, names)?),
        Word::Optional(t) => Ty::optional(resolve_word(t, names)?),
        Word::Name(n) => {
            if names.iter().any(|x| x == n) {
                Ty::Named(n.clone())
            } else if let Some((_, w)) = SPELLINGS.iter().find(|(s, _)| s == n) {
                return Err(format!("unknown type `{n}` (write `{w}`)"));
            } else if names.is_empty() {
                return Err(format!("unknown type `{n}`: define it under `types:`"));
            } else {
                return Err(format!("unknown type `{n}`{}", did_you_mean(n, names)));
            }
        }
    })
}

/// A type word in a position that takes no inline types (`returns:`, `input:`,
/// `choices:`, `check:`, state): a word or a name from `types:`.
pub(crate) fn type_word(node: &Node, path: &str, types: &TypeTable, d: &mut Diags) -> Option<Ty> {
    let NodeKind::Str(s) = &node.kind else {
        let msg = if node.as_map().is_some() {
            INLINE.to_string()
        } else {
            format!("expected a type, found {}", node.kind_name())
        };
        d.at(DiagCode::TypeMismatch, path, node, msg);
        return None;
    };
    type_text(s, node, path, types, d)
}

pub(crate) fn type_text(s: &str, node: &Node, path: &str, types: &TypeTable, d: &mut Diags) -> Option<Ty> {
    let names: Vec<String> = types.defs.keys().filter(|k| !k.contains('.')).cloned().collect();
    match parse_word(s) {
        Ok(Some(w)) => match resolve_word(&w, &names) {
            Ok(t) => Some(t),
            Err(m) => {
                d.at(DiagCode::TypeMismatch, path, node, m);
                None
            }
        },
        Ok(None) => {
            d.at(DiagCode::TypeMismatch, path, node, INLINE);
            None
        }
        Err(m) => {
            d.at(DiagCode::TypeMismatch, path, node, m);
            None
        }
    }
}

/// The `types:` block.
pub(crate) fn types_block(node: Option<&Node>, d: &mut Diags) -> TypeTable {
    let mut table = TypeTable::default();
    let Some(node) = node else { return table };
    let Some(entries) = expect_map(node, "types", d) else { return table };
    let mut names: Vec<String> = vec![];
    for (name, span, _) in entries {
        let path = join("types", name);
        if !agenz_model::ids::is_ident(name) {
            d.push(
                DiagCode::Parse,
                &path,
                Some(*span),
                format!("`{name}` is not a valid type name (letters, digits, `_`)"),
            );
        } else if BUILTIN_WORDS.contains(&name.as_str()) || SPELLINGS.iter().any(|(s, _)| s == name) {
            d.push(DiagCode::Parse, &path, Some(*span), format!("`{name}` is a built-in word and cannot name a type"));
        } else {
            names.push(name.clone());
        }
    }
    for (name, _, def) in entries {
        if !names.contains(name) {
            continue;
        }
        let path = join("types", name);
        if let Some(t) = type_def(def, &path, &names, d) {
            table.defs.insert(name.clone(), t);
        }
    }
    table
}

fn type_def(def: &Node, path: &str, names: &[String], d: &mut Diags) -> Option<TypeDef> {
    match &def.kind {
        NodeKind::Map(entries) if entries.len() == 1 && entries[0].0 == "one of" => {
            let (_, _, items) = &entries[0];
            choices_block(items, &join(path, "one of"), names, d).map(TypeDef::Sum)
        }
        NodeKind::Map(_) => record(def, path, names, d).map(TypeDef::Record),
        NodeKind::Str(s) if s.trim_start().starts_with("one of") => {
            let rest = s.trim_start()["one of".len()..].trim();
            let Some(list) = rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
                d.at(DiagCode::Parse, path, def, "write the choices as `one of [a, b, c]`, or as a `one of:` list");
                return None;
            };
            let mut variants = IndexMap::new();
            for item in list.split(',').map(str::trim).filter(|x| !x.is_empty()) {
                if !choice_name(item, path, def, d) {
                    continue;
                }
                if variants.insert(item.to_string(), None).is_some() {
                    d.at(DiagCode::Parse, path, def, format!("choice `{item}` is listed twice"));
                }
            }
            if variants.is_empty() {
                d.at(DiagCode::Parse, path, def, "a choice type needs at least one choice");
                return None;
            }
            Some(TypeDef::Sum(SumTy { variants }))
        }
        _ => {
            d.at(
                DiagCode::TypeMismatch,
                path,
                def,
                "a type is a record `{ field: type }` or a choice (`one of [a, b]`, or a `one of:` list)",
            );
            None
        }
    }
}

fn choice_name(n: &str, path: &str, at: &Node, d: &mut Diags) -> bool {
    if agenz_model::ids::is_ident(n) && n != "_" {
        true
    } else {
        d.at(DiagCode::Parse, path, at, format!("`{n}` is not a valid choice name (letters, digits, `_`)"));
        false
    }
}

/// `one of:` items: `- name` or `- name: { fields }`.
fn choices_block(items: &Node, path: &str, names: &[String], d: &mut Diags) -> Option<SumTy> {
    let Some(seq) = items.as_seq() else {
        d.at(DiagCode::Parse, path, items, "`one of:` takes a list: `- name` or `- name: { fields }`");
        return None;
    };
    let mut variants = IndexMap::new();
    for (i, it) in seq.iter().enumerate() {
        let ipath = format!("{path}[{i}]");
        let (name, payload) = match &it.kind {
            NodeKind::Str(s) => (s.clone(), None),
            NodeKind::Map(entries) if entries.len() == 1 => {
                let (n, _, fields) = &entries[0];
                let payload = match &fields.kind {
                    NodeKind::Null => None,
                    NodeKind::Map(_) => record(fields, &join(&ipath, n), names, d),
                    _ => {
                        d.at(
                            DiagCode::TypeMismatch,
                            &join(&ipath, n),
                            fields,
                            "a choice's fields are written `{ field: type }`",
                        );
                        None
                    }
                };
                (n.clone(), payload)
            }
            _ => {
                d.at(DiagCode::Parse, &ipath, it, "expected `- name` or `- name: { fields }`");
                continue;
            }
        };
        if !choice_name(&name, &ipath, it, d) {
            continue;
        }
        if variants.insert(name.clone(), payload).is_some() {
            d.at(DiagCode::Parse, &ipath, it, format!("choice `{name}` is listed twice"));
        }
    }
    if variants.is_empty() {
        d.at(DiagCode::Parse, path, items, "a choice type needs at least one choice");
        return None;
    }
    Some(SumTy { variants })
}

/// `{ field: type, ... }` inside `types:`: fields take type words and names only.
fn record(node: &Node, path: &str, names: &[String], d: &mut Diags) -> Option<RecordTy> {
    let entries = node.as_map()?;
    let mut fields = IndexMap::new();
    for (f, span, t) in entries {
        let fpath = join(path, f);
        if !agenz_model::ids::is_ident(f) {
            d.push(DiagCode::Parse, &fpath, Some(*span), format!("`{f}` is not a valid field name"));
            continue;
        }
        let NodeKind::Str(s) = &t.kind else {
            let msg = if t.as_map().is_some() {
                format!("a field's type is a word or a name: define `{f}`'s shape as its own type under `types:`")
            } else {
                format!("expected a type, found {}", t.kind_name())
            };
            d.at(DiagCode::TypeMismatch, &fpath, t, msg);
            continue;
        };
        match parse_word(s) {
            Ok(Some(w)) => match resolve_word(&w, names) {
                Ok(ty) => {
                    fields.insert(f.clone(), ty);
                }
                Err(m) => d.at(DiagCode::TypeMismatch, &fpath, t, m),
            },
            Ok(None) => d.at(
                DiagCode::TypeMismatch,
                &fpath,
                t,
                format!("a field's type is a word or a name: define `{f}`'s shape as its own type under `types:`"),
            ),
            Err(m) => d.at(DiagCode::TypeMismatch, &fpath, t, m),
        }
    }
    Some(RecordTy::new(fields))
}

/// A `state:` entry: how repeated writes combine.
pub(crate) fn state_word(node: &Node, path: &str, types: &TypeTable, d: &mut Diags) -> Option<FieldType> {
    let Some(s) = node.as_str() else {
        d.at(
            DiagCode::Parse,
            path,
            node,
            "a state field is declared with a word: `list of T`, `unique list of T`, `total`, `highest`, `lowest` or a type",
        );
        return None;
    };
    let s = s.trim();
    match s {
        "total" => return Some(FieldType::Sum { of: NumTy::Number }),
        "highest" => return Some(FieldType::Max { of: NumTy::Number }),
        "lowest" => return Some(FieldType::Min { of: NumTy::Number }),
        _ => {}
    }
    if let Some(rest) = s.strip_prefix("unique list of ") {
        return type_text(rest, node, path, types, d).map(|of| FieldType::Set { of });
    }
    if let Some(rest) = s.strip_prefix("list of ") {
        return type_text(rest, node, path, types, d).map(|of| FieldType::List { of });
    }
    type_text(s, node, path, types, d).map(|of| FieldType::Last { of })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::text("text", Some(Word::Text))]
    #[case::yes_no("yes/no", Some(Word::YesNo))]
    #[case::list("list of Finding", Some(Word::List(Box::new(Word::Name("Finding".into())))))]
    #[case::optional_list("list of text?", Some(Word::Optional(Box::new(Word::List(Box::new(Word::Text))))))]
    #[case::inline_record("{ a: text }", None)]
    #[case::inline_list_of_record("list of { a: text }", None)]
    #[case::inline_choice("one of [a, b]", None)]
    fn words(#[case] src: &str, #[case] expected: Option<Word>) {
        assert_eq!(parse_word(src).unwrap(), expected);
    }

    #[rstest]
    #[case::empty("")]
    #[case::two_words("big text")]
    fn word_errors(#[case] src: &str) {
        assert!(parse_word(src).is_err());
    }
}
