//! Extraction of `ask(...)` and `ask:<human>(...)` calls from expression text.
//!
//! `ask` is not CEL: it names who is asked (`ask:admin(...)`; a plain `ask(...)` asks the
//! run's caller) and has named arguments (`select: many`). Before an expression is
//! parsed, every call is cut out, parsed here, and replaced by a reference `$__askN`
//! that the engine binds to the answer.

use serde_json::Value;

use crate::ExprDiag;
use crate::lexer::{Tok, Token, lex};

/// Where an ask's choices come from.
#[derive(Clone, Debug, PartialEq)]
pub enum AskChoices {
    /// A declared sum type name.
    Type(String),
    /// An expression (a list from state), as source text.
    Expr(String),
}

/// One parsed `ask(...)` call.
#[derive(Clone, Debug, PartialEq)]
pub struct AskCall {
    /// Byte span of the call in the original source.
    pub start: usize,
    pub end: usize,
    /// The reference that replaced it (without `$`), e.g. `__ask0`.
    pub placeholder: String,
    pub question: String,
    pub choices: AskChoices,
    /// `one` or `many` as written (validated by the loader).
    pub select: Option<String>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub custom: Option<bool>,
    /// The human named after `ask:`; `None` for a plain `ask(...)` (the caller).
    pub to: Option<String>,
    pub timeout: Option<String>,
    pub default: Option<Value>,
    /// Named arguments that are not known (reported by the loader).
    pub unknown_args: Vec<String>,
}

/// Whether `src` contains an `ask(` or `ask:<name>(` call.
pub fn has_ask(src: &str) -> bool {
    match lex(src) {
        Ok(toks) => find_asks(&toks).next().is_some(),
        Err(_) => src.contains("ask("),
    }
}

fn find_asks(toks: &[Token]) -> impl Iterator<Item = usize> + '_ {
    (0..toks.len()).filter(move |&i| {
        matches!(&toks[i].tok, Tok::Ident(n) if n == "ask")
            && (i == 0 || toks[i - 1].tok != Tok::Dot)
            && open_paren(toks, i).is_some()
    })
}

/// For an `ask` at token `i`: the index of its `(`, and the human it names, if any.
/// `ask(` asks the caller; `ask:name(` asks `name`.
fn open_paren(toks: &[Token], i: usize) -> Option<(usize, Option<String>)> {
    match toks.get(i + 1).map(|t| &t.tok) {
        Some(Tok::LParen) => Some((i + 1, None)),
        Some(Tok::Colon) => match (toks.get(i + 2).map(|t| &t.tok), toks.get(i + 3).map(|t| &t.tok)) {
            (Some(Tok::Ident(name)), Some(Tok::LParen)) if toks[i + 2].start == toks[i + 1].end => {
                Some((i + 3, Some(name.clone())))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Cut every `ask(...)` out of `src`. Placeholders are numbered from `first_index`.
/// Returns the rewritten source and the calls in source order.
pub fn extract_asks(src: &str, first_index: usize) -> Result<(String, Vec<AskCall>), ExprDiag> {
    let toks = lex(src)?;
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
            return Err(ExprDiag::new("`ask(...)` cannot be nested in another ask", toks[i].start, toks[i].end));
        }
        let (open, to) = open_paren(&toks, i).expect("found by find_asks");
        // Find the matching close paren.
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
                    return Err(ExprDiag::new("unterminated `ask(`", toks[i].start, src.len()));
                }
                _ => {}
            }
            j += 1;
        }
        skip_until = j;
        let call_start = toks[i].start;
        let call_end = toks[j].end;
        let placeholder = format!("__ask{}", first_index + n);
        let mut call = parse_call(src, &toks, &arg_bounds, call_start, call_end, placeholder.clone())?;
        call.to = to;
        out.push_str(&src[last..call_start]);
        out.push('$');
        out.push_str(&placeholder);
        last = call_end;
        calls.push(call);
    }
    out.push_str(&src[last..]);
    Ok((out, calls))
}

const NAMED: &[&str] = &["select", "min", "max", "custom", "timeout", "default"];

fn parse_call(
    src: &str,
    toks: &[Token],
    args: &[(usize, usize)],
    start: usize,
    end: usize,
    placeholder: String,
) -> Result<AskCall, ExprDiag> {
    let mut positional: Vec<(usize, usize)> = vec![];
    let mut call = AskCall {
        start,
        end,
        placeholder,
        question: String::new(),
        choices: AskChoices::Expr(String::new()),
        select: None,
        min: None,
        max: None,
        custom: None,
        to: None,
        timeout: None,
        default: None,
        unknown_args: vec![],
    };
    for &(a, b) in args {
        let is_named =
            b - a >= 2 && matches!(&toks[a].tok, Tok::Ident(_)) && matches!(toks[a + 1].tok, Tok::Colon | Tok::Assign);
        if !is_named {
            if call.select.is_some() || call.min.is_some() || call.custom.is_some() {
                return Err(ExprDiag::new(
                    "positional arguments must come before named ones",
                    toks[a].start,
                    toks[b - 1].end,
                ));
            }
            positional.push((a, b));
            continue;
        }
        let Tok::Ident(name) = &toks[a].tok else { unreachable!() };
        let vs = toks[a + 2].start;
        let ve = toks[b - 1].end;
        if a + 2 >= b {
            return Err(ExprDiag::new(format!("`{name}:` needs a value"), toks[a].start, toks[a + 1].end));
        }
        let text = src[vs..ve].trim();
        let bad = |what: &str| ExprDiag::new(format!("`{name}` must be {what}"), vs, ve);
        match name.as_str() {
            "select" => call.select = Some(text.trim_matches(|c| c == '"' || c == '\'').to_string()),
            "min" => call.min = Some(text.parse().map_err(|_| bad("an integer"))?),
            "max" => call.max = Some(text.parse().map_err(|_| bad("an integer"))?),
            "custom" => {
                call.custom = Some(match text {
                    "true" => true,
                    "false" => false,
                    _ => return Err(bad("true or false")),
                })
            }
            "via" => {
                let who = text.trim_matches(|c| c == '"' || c == '\'');
                return Err(ExprDiag::new(
                    format!("`via:` is gone: name who is asked after `ask:`, as in `ask:{who}(...)`"),
                    toks[a].start,
                    ve,
                ));
            }
            "timeout" => call.timeout = Some(text.trim_matches(|c| c == '"' || c == '\'').to_string()),
            "default" => call.default = Some(literal(text).ok_or_else(|| bad("a literal value"))?),
            other => {
                if NAMED.contains(&other) {
                    unreachable!()
                }
                call.unknown_args.push(other.to_string());
            }
        }
    }
    if positional.len() != 2 {
        return Err(ExprDiag::new("`ask` needs a question and choices: ask(\"question\", Choices, ...)", start, end));
    }
    let (qa, qb) = positional[0];
    match (&toks[qa].tok, qb - qa) {
        (Tok::Str(s), 1) => call.question = s.clone(),
        _ => {
            return Err(ExprDiag::new(
                "the question of `ask` must be a string literal",
                toks[qa].start,
                toks[qb - 1].end,
            ));
        }
    }
    let (ca, cb) = positional[1];
    let ctext = src[toks[ca].start..toks[cb - 1].end].trim().to_string();
    call.choices = match (&toks[ca].tok, cb - ca) {
        (Tok::Ident(n), 1) => AskChoices::Type(n.clone()),
        _ => AskChoices::Expr(ctext),
    };
    Ok(call)
}

/// Parse a literal (`"x"`, `1`, `true`, `null`, `[...]`, `{...}`, or a bare identifier
/// which is taken as a string, e.g. a unit variant name).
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
        let (out, calls) =
            extract_asks(r#"ask("Labels?", $suggested, select: many, min: 1, max: 3, custom: true)"#, 0).unwrap();
        assert_eq!(out, "$__ask0");
        let c = &calls[0];
        assert_eq!(c.question, "Labels?");
        assert_eq!(c.choices, AskChoices::Expr("$suggested".into()));
        assert_eq!(c.select.as_deref(), Some("many"));
        assert_eq!((c.min, c.max, c.custom), (Some(1), Some(3), Some(true)));
    }

    #[test]
    fn type_choices_and_defaults() {
        let (out, calls) = extract_asks(
            r#"size($x) > 0 && ask:review_queue("How?", RefundChoice, timeout: 2h, default: Approve) == "Approve""#,
            3,
        )
        .unwrap();
        assert_eq!(out, r#"size($x) > 0 && $__ask3 == "Approve""#);
        assert_eq!(calls[0].choices, AskChoices::Type("RefundChoice".into()));
        assert_eq!(calls[0].to.as_deref(), Some("review_queue"));
        assert_eq!(calls[0].timeout.as_deref(), Some("2h"));
        assert_eq!(calls[0].default, Some(json!("Approve")));
    }

    #[rstest]
    #[case::colon_space(r#"ask("q", R, custom: true)"#)]
    #[case::colon_tight(r#"ask("q", R, custom:true)"#)]
    #[case::equals(r#"ask("q", R, custom=true)"#)]
    fn named_arg_spellings(#[case] src: &str) {
        let (_, calls) = extract_asks(src, 0).unwrap();
        assert_eq!(calls[0].custom, Some(true), "{src}");
    }

    #[rstest]
    #[case::caller("ask(\"q\", R)", None)]
    #[case::named("ask:admin(\"q\", R)", Some("admin"))]
    #[case::named_in_expr("$ok && ask:moderator(\"q\", R) == \"A\"", Some("moderator"))]
    fn who_is_asked(#[case] src: &str, #[case] to: Option<&str>) {
        let (out, calls) = extract_asks(src, 0).unwrap();
        assert!(out.contains("$__ask0"), "{out}");
        assert_eq!(calls[0].to.as_deref(), to);
    }

    #[rstest]
    #[case::non_literal_question("ask($q, X)")]
    #[case::missing_choices("ask(\"q\")")]
    #[case::unclosed_call("ask(\"q\", X")]
    #[case::via_is_gone("ask(\"q\", X, via: admin)")]
    #[case::unclosed_named_call("ask:admin(\"q\", X")]
    fn rejects_bad_calls(#[case] src: &str) {
        assert!(extract_asks(src, 0).is_err());
    }

    #[rstest]
    #[case::ref_named_like_ask("$task(1)")]
    #[case::ask_method("$x.ask(1)")]
    #[case::spaced_colon("ask : admin(1)")]
    #[case::no_call("ask:admin")]
    fn has_ask_ignores_lookalikes(#[case] src: &str) {
        assert!(!has_ask(src));
    }
}
