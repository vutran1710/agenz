//! Extraction of `ask(...)` calls from expression text.
//!
//! `ask` is not CEL: it has named arguments (`select: many`). Before an expression is
//! parsed, every `ask(...)` call is cut out, parsed here, and replaced by a reference
//! `$__askN` that the engine binds to the answer.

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
    pub via: Option<String>,
    pub timeout: Option<String>,
    pub default: Option<Value>,
    /// Named arguments that are not known (reported by the loader).
    pub unknown_args: Vec<String>,
}

/// Whether `src` contains an `ask(` call.
pub fn has_ask(src: &str) -> bool {
    match lex(src) {
        Ok(toks) => find_asks(&toks).next().is_some(),
        Err(_) => src.contains("ask("),
    }
}

fn find_asks(toks: &[Token]) -> impl Iterator<Item = usize> + '_ {
    (0..toks.len()).filter(move |&i| {
        matches!(&toks[i].tok, Tok::Ident(n) if n == "ask")
            && toks.get(i + 1).is_some_and(|t| t.tok == Tok::LParen)
            && (i == 0 || toks[i - 1].tok != Tok::Dot)
    })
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
        // Find the matching close paren.
        let mut depth = 0i32;
        let mut j = i + 1;
        let mut arg_bounds: Vec<(usize, usize)> = vec![];
        let mut arg_start = i + 2;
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
        let call = parse_call(src, &toks, &arg_bounds, call_start, call_end, placeholder.clone())?;
        out.push_str(&src[last..call_start]);
        out.push('$');
        out.push_str(&placeholder);
        last = call_end;
        calls.push(call);
    }
    out.push_str(&src[last..]);
    Ok((out, calls))
}

const NAMED: &[&str] = &["select", "min", "max", "custom", "via", "timeout", "default"];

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
        via: None,
        timeout: None,
        default: None,
        unknown_args: vec![],
    };
    for &(a, b) in args {
        let is_named =
            b - a >= 2 && matches!(&toks[a].tok, Tok::Ident(_)) && matches!(toks[a + 1].tok, Tok::Colon | Tok::Assign);
        if !is_named {
            if call.select.is_some() || call.min.is_some() || call.custom.is_some() || call.via.is_some() {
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
            "via" => call.via = Some(text.trim_matches(|c| c == '"' || c == '\'').to_string()),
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
            r#"size($x) > 0 && ask("How?", RefundChoice, via: review_queue, timeout: 2h, default: Approve) == "Approve""#,
            3,
        )
        .unwrap();
        assert_eq!(out, r#"size($x) > 0 && $__ask3 == "Approve""#);
        assert_eq!(calls[0].choices, AskChoices::Type("RefundChoice".into()));
        assert_eq!(calls[0].via.as_deref(), Some("review_queue"));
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
    #[case::non_literal_question("ask($q, X)")]
    #[case::missing_choices("ask(\"q\")")]
    #[case::unclosed_call("ask(\"q\", X")]
    fn rejects_bad_calls(#[case] src: &str) {
        assert!(extract_asks(src, 0).is_err());
    }

    #[rstest]
    #[case::ref_named_like_ask("$task(1)")]
    #[case::ask_method("$x.ask(1)")]
    fn has_ask_ignores_lookalikes(#[case] src: &str) {
        assert!(!has_ask(src));
    }
}
