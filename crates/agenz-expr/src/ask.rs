//! Extraction of inline asks, `ask.<person>("question", choices, pick: many, ...)`, from
//! expression text.
//!
//! An inline ask is not CEL: it names who is asked and takes named arguments. Before an
//! expression is parsed, every call is cut out, parsed here, and replaced by a reference
//! `$__askN` that the engine binds to the answer.

use serde_json::Value;

use crate::ExprDiag;
use crate::lexer::{Tok, Token, lex};

/// Where an inline ask's choices come from.
#[derive(Clone, Debug, PartialEq)]
pub enum AskChoices {
    /// No choices: a free-text answer.
    None,
    /// `yes/no`.
    YesNo,
    /// A type name from `types:`.
    Type(String),
    /// A `$` expression giving a list, as source text.
    Expr(String),
}

/// One parsed `ask.<person>(...)` call.
#[derive(Clone, Debug, PartialEq)]
pub struct AskCall {
    /// Byte span of the call in the original source.
    pub start: usize,
    pub end: usize,
    /// The reference that replaced it (without `$`), e.g. `__ask0`.
    pub placeholder: String,
    /// Who is asked: the name after `ask.`.
    pub person: String,
    /// The question: a string literal, possibly a template.
    pub question: String,
    pub choices: AskChoices,
    /// `pick:` as written (`one` or `many`; checked by the loader).
    pub pick: Option<String>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub allow_other: Option<bool>,
    /// `timeout:` as written (`24h`).
    pub timeout: Option<String>,
    pub default: Option<Value>,
    /// Named arguments that are not known (reported by the loader).
    pub unknown_args: Vec<String>,
}

/// Named arguments of an inline ask.
pub const NAMED_ARGS: &[&str] = &["pick", "min", "max", "allow_other", "timeout", "default"];

/// Whether `src` contains an inline `ask.<person>(` call (or the old `ask(` / `ask:x(`
/// forms, which are reported with a pointer to the new one).
pub fn has_ask(src: &str) -> bool {
    match lex(src) {
        Ok(toks) => find_asks(&toks).next().is_some() || old_form(&toks).is_some(),
        Err(_) => src.contains("ask."),
    }
}

fn find_asks(toks: &[Token]) -> impl Iterator<Item = usize> + '_ {
    (0..toks.len()).filter(move |&i| {
        matches!(&toks[i].tok, Tok::Ident(n) if n == "ask")
            && (i == 0 || !matches!(toks[i - 1].tok, Tok::Dot))
            && open_paren(toks, i).is_some()
    })
}

/// For an `ask` at token `i`: the index of its `(` and the person, for `ask.<person>(`.
fn open_paren(toks: &[Token], i: usize) -> Option<(usize, String)> {
    match (toks.get(i + 1).map(|t| &t.tok), toks.get(i + 2).map(|t| &t.tok), toks.get(i + 3).map(|t| &t.tok)) {
        (Some(Tok::Dot), Some(Tok::Ident(name)), Some(Tok::LParen)) => Some((i + 3, name.clone())),
        _ => None,
    }
}

/// The start of an old-style `ask(` or `ask:name(` call, if any.
fn old_form(toks: &[Token]) -> Option<usize> {
    (0..toks.len()).find(|&i| {
        matches!(&toks[i].tok, Tok::Ident(n) if n == "ask")
            && (i == 0 || !matches!(toks[i - 1].tok, Tok::Dot))
            && match toks.get(i + 1).map(|t| &t.tok) {
                Some(Tok::LParen) => true,
                Some(Tok::Colon) => matches!(
                    (toks.get(i + 2).map(|t| &t.tok), toks.get(i + 3).map(|t| &t.tok)),
                    (Some(Tok::Ident(_)), Some(Tok::LParen))
                ),
                _ => false,
            }
    })
}

/// Cut every `ask.<person>(...)` out of `src`. Placeholders are numbered from
/// `first_index`. Returns the rewritten source and the calls in source order.
pub fn extract_asks(src: &str, first_index: usize) -> Result<(String, Vec<AskCall>), ExprDiag> {
    let toks = lex(src)?;
    if let Some(i) = old_form(&toks) {
        return Err(ExprDiag::new(
            "name who is asked after `ask.`, as in `ask.customer(\"Which draft?\", $drafts)`",
            toks[i].start,
            toks[i].end,
        ));
    }
    let starts: Vec<usize> = find_asks(&toks).collect();
    if starts.is_empty() {
        return Ok((src.to_string(), vec![]));
    }
    let mut calls = vec![];
    let mut out = String::new();
    let mut last = 0;
    let mut skip_until = 0usize;
    for (n, &i) in starts.iter().enumerate() {
        if i < skip_until {
            return Err(ExprDiag::new("an ask cannot be nested in another ask", toks[i].start, toks[i].end));
        }
        let (open, person) = open_paren(&toks, i).expect("found by find_asks");
        // Find the matching close paren and the top-level argument bounds.
        let mut depth = 0i32;
        let mut j = open;
        let mut arg_bounds: Vec<(usize, usize)> = vec![];
        let mut arg_start = open + 1;
        loop {
            let t = &toks[j];
            match t.tok {
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        if arg_start < j {
                            arg_bounds.push((arg_start, j));
                        }
                        break;
                    }
                }
                Tok::Comma if depth == 1 => {
                    arg_bounds.push((arg_start, j));
                    arg_start = j + 1;
                }
                Tok::Eof => {
                    return Err(ExprDiag::new(format!("unterminated `ask.{person}(`"), toks[i].start, src.len()));
                }
                _ => {}
            }
            j += 1;
        }
        skip_until = j;
        let call_start = toks[i].start;
        let call_end = toks[j].end;
        let placeholder = format!("__ask{}", first_index + n);
        let call = parse_call(src, &toks, &arg_bounds, call_start, call_end, placeholder.clone(), person)?;
        out.push_str(&src[last..call_start]);
        out.push('$');
        out.push_str(&placeholder);
        last = call_end;
        calls.push(call);
    }
    out.push_str(&src[last..]);
    Ok((out, calls))
}

fn parse_call(
    src: &str,
    toks: &[Token],
    args: &[(usize, usize)],
    start: usize,
    end: usize,
    placeholder: String,
    person: String,
) -> Result<AskCall, ExprDiag> {
    let mut positional: Vec<(usize, usize)> = vec![];
    let mut call = AskCall {
        start,
        end,
        placeholder,
        person,
        question: String::new(),
        choices: AskChoices::None,
        pick: None,
        min: None,
        max: None,
        allow_other: None,
        timeout: None,
        default: None,
        unknown_args: vec![],
    };
    let mut named_seen = false;
    for &(a, b) in args {
        let is_named =
            b - a >= 2 && matches!(&toks[a].tok, Tok::Ident(_)) && matches!(toks[a + 1].tok, Tok::Colon | Tok::Assign);
        if !is_named {
            if named_seen {
                return Err(ExprDiag::new(
                    "the question and choices come before named arguments",
                    toks[a].start,
                    toks[b - 1].end,
                ));
            }
            positional.push((a, b));
            continue;
        }
        named_seen = true;
        let Tok::Ident(name) = &toks[a].tok else { unreachable!("checked above") };
        if a + 2 >= b {
            return Err(ExprDiag::new(format!("`{name}:` needs a value"), toks[a].start, toks[a + 1].end));
        }
        let vs = toks[a + 2].start;
        let ve = toks[b - 1].end;
        let text = src[vs..ve].trim();
        let bad = |what: &str| ExprDiag::new(format!("`{name}` must be {what}"), vs, ve);
        let unquote = |t: &str| t.trim_matches(|c| c == '"' || c == '\'').to_string();
        match name.as_str() {
            "pick" => call.pick = Some(unquote(text)),
            "min" => call.min = Some(text.parse().map_err(|_| bad("an integer"))?),
            "max" => call.max = Some(text.parse().map_err(|_| bad("an integer"))?),
            "allow_other" => {
                call.allow_other = Some(match text {
                    "true" | "yes" => true,
                    "false" | "no" => false,
                    _ => return Err(bad("true or false")),
                })
            }
            "timeout" => call.timeout = Some(unquote(text)),
            "default" => call.default = Some(literal(text).ok_or_else(|| bad("a literal value"))?),
            other => call.unknown_args.push(other.to_string()),
        }
    }
    let usage = "an inline ask is `ask.<person>(\"question\", choices, ...)`";
    if positional.is_empty() || positional.len() > 2 {
        return Err(ExprDiag::new(usage, start, end));
    }
    let (qa, qb) = positional[0];
    match (&toks[qa].tok, qb - qa) {
        (Tok::Str(s), 1) => call.question = s.clone(),
        _ => {
            return Err(ExprDiag::new(
                "the question of an inline ask must be a string literal",
                toks[qa].start,
                toks[qb - 1].end,
            ));
        }
    }
    if let Some(&(ca, cb)) = positional.get(1) {
        let ctext = src[toks[ca].start..toks[cb - 1].end].trim().to_string();
        call.choices = match (&toks[ca].tok, cb - ca) {
            (Tok::Ident(n), 1) => AskChoices::Type(n.clone()),
            _ if ctext.replace(' ', "") == "yes/no" => AskChoices::YesNo,
            (Tok::LBracket, _) => {
                return Err(ExprDiag::new(
                    "choices are a type name, `yes/no`, or a `$` list; define fixed choices under `types:`",
                    toks[ca].start,
                    toks[cb - 1].end,
                ));
            }
            _ => AskChoices::Expr(ctext),
        };
    }
    Ok(call)
}

/// Parse a literal (`"x"`, `1`, `true`, `null`, `[...]`, `{...}`, or a bare identifier
/// which is taken as a string, e.g. a choice name).
fn literal(text: &str) -> Option<Value> {
    if crate::ids_like(text) && !matches!(text, "true" | "false" | "null") {
        return Some(Value::String(text.to_string()));
    }
    let e = crate::parser::parse(text).ok()?;
    crate::eval::const_value(&e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::json;

    #[test]
    fn extracts_calls() {
        let (out, calls) = extract_asks(
            r#"ask.editor("Labels?", $suggested, pick: many, min: 1, max: 3, allow_other: true, timeout: 24h)"#,
            0,
        )
        .unwrap();
        assert_eq!(out, "$__ask0");
        let c = &calls[0];
        assert_eq!(c.person, "editor");
        assert_eq!(c.question, "Labels?");
        assert_eq!(c.choices, AskChoices::Expr("$suggested".into()));
        assert_eq!(c.pick.as_deref(), Some("many"));
        assert_eq!((c.min, c.max, c.allow_other), (Some(1), Some(3), Some(true)));
        assert_eq!(c.timeout.as_deref(), Some("24h"));
    }

    #[rstest]
    #[case::type_name(r#"ask.lead("How?", Refund)"#, AskChoices::Type("Refund".into()))]
    #[case::yes_no(r#"ask.lead("Ok?", yes/no)"#, AskChoices::YesNo)]
    #[case::expr(r#"ask.lead("Which?", $drafts.map(d, d.title))"#, AskChoices::Expr("$drafts.map(d, d.title)".into()))]
    #[case::free_text(r#"ask.lead("Why?")"#, AskChoices::None)]
    fn choices(#[case] src: &str, #[case] expected: AskChoices) {
        let (_, calls) = extract_asks(src, 0).unwrap();
        assert_eq!(calls[0].choices, expected);
    }

    #[test]
    fn placeholders_number_from_first_index() {
        let (out, calls) =
            extract_asks(r#"size($x) > 0 and ask.admin("How?", Refund, default: approve) == "approve""#, 3).unwrap();
        assert_eq!(out, r#"size($x) > 0 and $__ask3 == "approve""#);
        assert_eq!(calls[0].default, Some(json!("approve")));
    }

    #[rstest]
    #[case::colon_space(r#"ask.a("q", R, allow_other: true)"#)]
    #[case::colon_tight(r#"ask.a("q", R, allow_other:true)"#)]
    #[case::equals(r#"ask.a("q", R, allow_other=true)"#)]
    fn named_arg_spellings(#[case] src: &str) {
        let (_, calls) = extract_asks(src, 0).unwrap();
        assert_eq!(calls[0].allow_other, Some(true), "{src}");
    }

    #[rstest]
    #[case::non_literal_question("ask.a($q, X)")]
    #[case::no_arguments("ask.a()")]
    #[case::literal_list("ask.a(\"q\", [yes, no])")]
    #[case::unclosed_call("ask.a(\"q\", X")]
    #[case::old_caller_form("ask(\"q\", X)")]
    #[case::old_named_form("ask:admin(\"q\", X)")]
    #[case::positional_after_named("ask.a(\"q\", pick: many, X)")]
    fn rejects_bad_calls(#[case] src: &str) {
        assert!(extract_asks(src, 0).is_err(), "{src}");
    }

    #[rstest]
    #[case::ref_named_like_ask("$task(1)")]
    #[case::ask_method("$x.ask.b(1)")]
    #[case::no_call("ask.admin")]
    #[case::field_named_ask("$ask.admin")]
    fn has_ask_ignores_lookalikes(#[case] src: &str) {
        assert!(!has_ask(src), "{src}");
    }
}
