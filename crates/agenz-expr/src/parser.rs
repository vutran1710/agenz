//! Pratt parser for the CEL subset.
//!
//! Precedence, lowest first: `?:`, `??`, `||` / `or`, `&&` / `and`, the word `not`,
//! relations (`== != < <= > >= in`), `+ -`, `* / %`, unary `! -`, member access / index /
//! call. The word `not` binds looser than comparisons, as in Python: `not $a == 1` is
//! `not ($a == 1)`; `!` binds tightly, as in CEL.

use serde_json::{Number, Value};

use crate::ExprDiag;
use crate::ast::{BinOp, Expr, Kind, MacroKind, UnOp};
use crate::lexer::{Tok, Token, lex};

const MAX_DEPTH: usize = 128;

pub fn parse(src: &str) -> Result<Expr, ExprDiag> {
    let toks = lex(src)?;
    let mut p = Parser { toks, pos: 0, depth: 0 };
    let e = p.expr()?;
    let t = p.peek();
    if t.tok != Tok::Eof {
        return Err(ExprDiag::new(format!("unexpected {}", describe(&t.tok)), t.start, t.end));
    }
    Ok(e)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    depth: usize,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Eof => "end of expression".into(),
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Ref(s) => format!("`${s}`"),
        Tok::Str(_) => "string".into(),
        Tok::Int(_) | Tok::Float(_) => "number".into(),
        other => format!("`{}`", tok_text(other)),
    }
}

fn tok_text(t: &Tok) -> &'static str {
    match t {
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::Dot => ".",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::Question => "?",
        Tok::Coalesce => "??",
        Tok::Assign => "=",
        Tok::Not => "!",
        Tok::NotWord => "not",
        Tok::Minus => "-",
        Tok::Plus => "+",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::Eq => "==",
        Tok::Ne => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::And => "&&",
        Tok::Or => "||",
        Tok::In => "in",
        Tok::True => "true",
        Tok::False => "false",
        Tok::Null => "null",
        _ => "?",
    }
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos]
    }
    fn next(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if &self.peek().tok == t {
            self.next();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: Tok) -> Result<Token, ExprDiag> {
        let cur = self.peek().clone();
        if cur.tok == t {
            Ok(self.next())
        } else {
            Err(ExprDiag::new(format!("expected `{}`, found {}", tok_text(&t), describe(&cur.tok)), cur.start, cur.end))
        }
    }
    fn enter(&mut self) -> Result<(), ExprDiag> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            let t = self.peek();
            return Err(ExprDiag::new("expression nested too deeply", t.start, t.end));
        }
        Ok(())
    }

    fn expr(&mut self) -> Result<Expr, ExprDiag> {
        self.enter()?;
        let cond = self.coalesce()?;
        let r = if self.eat(&Tok::Question) {
            let a = self.expr()?;
            self.expect(Tok::Colon)?;
            let b = self.expr()?;
            let (s, e) = (cond.start, b.end);
            Ok(Expr::new(Kind::Cond(Box::new(cond), Box::new(a), Box::new(b)), s, e))
        } else {
            Ok(cond)
        };
        self.depth -= 1;
        r
    }

    fn coalesce(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.or()?;
        while self.eat(&Tok::Coalesce) {
            let r = self.or()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::Coalesce(Box::new(l), Box::new(r)), s, e);
        }
        Ok(l)
    }

    fn or(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.and()?;
        while self.eat(&Tok::Or) {
            let r = self.and()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::Or(Box::new(l), Box::new(r)), s, e);
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.not_word()?;
        while self.eat(&Tok::And) {
            let r = self.not_word()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::And(Box::new(l), Box::new(r)), s, e);
        }
        Ok(l)
    }

    fn not_word(&mut self) -> Result<Expr, ExprDiag> {
        let t = self.peek().clone();
        if t.tok != Tok::NotWord {
            return self.relation();
        }
        self.next();
        self.enter()?;
        let e = self.not_word()?;
        self.depth -= 1;
        let end = e.end;
        Ok(Expr::new(Kind::Unary(UnOp::Not, Box::new(e)), t.start, end))
    }

    fn relation(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.additive()?;
        loop {
            let op = match self.peek().tok {
                Tok::Eq => BinOp::Eq,
                Tok::Ne => BinOp::Ne,
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                Tok::In => BinOp::In,
                _ => return Ok(l),
            };
            self.next();
            let r = self.additive()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::Binary(op, Box::new(l), Box::new(r)), s, e);
        }
    }

    fn additive(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.multiplicative()?;
        loop {
            let op = match self.peek().tok {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => return Ok(l),
            };
            self.next();
            let r = self.multiplicative()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::Binary(op, Box::new(l), Box::new(r)), s, e);
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, ExprDiag> {
        let mut l = self.unary()?;
        loop {
            let op = match self.peek().tok {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Rem,
                _ => return Ok(l),
            };
            self.next();
            let r = self.unary()?;
            let (s, e) = (l.start, r.end);
            l = Expr::new(Kind::Binary(op, Box::new(l), Box::new(r)), s, e);
        }
    }

    fn unary(&mut self) -> Result<Expr, ExprDiag> {
        let t = self.peek().clone();
        match t.tok {
            Tok::Not => {
                self.next();
                self.enter()?;
                let e = self.unary()?;
                self.depth -= 1;
                let end = e.end;
                Ok(Expr::new(Kind::Unary(UnOp::Not, Box::new(e)), t.start, end))
            }
            Tok::Minus => {
                self.next();
                self.enter()?;
                let e = self.unary()?;
                self.depth -= 1;
                let end = e.end;
                // Fold negative literals so that i64::MIN parses.
                if let Kind::Lit(Value::Number(n)) = &e.kind {
                    if let Some(i) = n.as_i64() {
                        return Ok(Expr::new(Kind::Lit(Value::Number(Number::from(-i))), t.start, end));
                    }
                    if let Some(f) = n.as_f64().and_then(|f| Number::from_f64(-f)) {
                        return Ok(Expr::new(Kind::Lit(Value::Number(f)), t.start, end));
                    }
                }
                Ok(Expr::new(Kind::Unary(UnOp::Neg, Box::new(e)), t.start, end))
            }
            _ => self.member(),
        }
    }

    fn member(&mut self) -> Result<Expr, ExprDiag> {
        let mut e = self.primary()?;
        loop {
            match self.peek().tok {
                Tok::Dot => {
                    self.next();
                    let nt = self.next();
                    let name = match nt.tok {
                        Tok::Ident(n) => n,
                        // Allow keywords as field names after a dot.
                        Tok::In => "in".into(),
                        Tok::True => "true".into(),
                        Tok::False => "false".into(),
                        Tok::Null => "null".into(),
                        Tok::NotWord => "not".into(),
                        Tok::And => "and".into(),
                        Tok::Or => "or".into(),
                        other => {
                            return Err(ExprDiag::new(
                                format!("expected a field name after `.`, found {}", describe(&other)),
                                nt.start,
                                nt.end,
                            ));
                        }
                    };
                    if self.peek().tok == Tok::LParen {
                        self.next();
                        let args = self.args(Tok::RParen)?;
                        let end = self.toks[self.pos - 1].end;
                        e = self.method(e, name, args, end)?;
                    } else {
                        let (s, en) = (e.start, nt.end);
                        e = Expr::new(Kind::Select(Box::new(e), name), s, en);
                    }
                }
                Tok::LBracket => {
                    self.next();
                    let i = self.expr()?;
                    let close = self.expect(Tok::RBracket)?;
                    let s = e.start;
                    e = Expr::new(Kind::Index(Box::new(e), Box::new(i)), s, close.end);
                }
                _ => return Ok(e),
            }
        }
    }

    fn method(&mut self, target: Expr, name: String, mut args: Vec<Expr>, end: usize) -> Result<Expr, ExprDiag> {
        let kind = match name.as_str() {
            "all" => Some(MacroKind::All),
            "exists" => Some(MacroKind::Exists),
            "exists_one" => Some(MacroKind::ExistsOne),
            "map" => Some(MacroKind::Map),
            "filter" => Some(MacroKind::Filter),
            _ => None,
        };
        if let Some(kind) = kind {
            let ok_arity = match kind {
                MacroKind::Map => args.len() == 2 || args.len() == 3,
                _ => args.len() == 2,
            };
            if !ok_arity {
                return Err(ExprDiag::new(format!("wrong number of arguments to `{name}`"), target.start, end));
            }
            let first = args.remove(0);
            let Kind::Ident(var) = first.kind else {
                return Err(ExprDiag::new(
                    format!("the first argument of `{name}` must be a variable name"),
                    first.start,
                    first.end,
                ));
            };
            let a = args.remove(0);
            let b = args.pop();
            let s = target.start;
            return Ok(Expr::new(
                Kind::Macro { kind, target: Box::new(target), var, a: Box::new(a), b: b.map(Box::new) },
                s,
                end,
            ));
        }
        let s = target.start;
        Ok(Expr::new(Kind::Method(Box::new(target), name, args), s, end))
    }

    fn args(&mut self, close: Tok) -> Result<Vec<Expr>, ExprDiag> {
        let mut out = vec![];
        if self.eat(&close) {
            return Ok(out);
        }
        loop {
            out.push(self.expr()?);
            if self.eat(&Tok::Comma) {
                if self.eat(&close) {
                    return Ok(out);
                }
                continue;
            }
            self.expect(close.clone())?;
            return Ok(out);
        }
    }

    fn primary(&mut self) -> Result<Expr, ExprDiag> {
        let t = self.next();
        let lit = |v: Value| Ok(Expr::new(Kind::Lit(v), t.start, t.end));
        match t.tok.clone() {
            Tok::Int(i) => lit(Value::Number(Number::from(i))),
            Tok::Float(f) => match Number::from_f64(f) {
                Some(n) => lit(Value::Number(n)),
                None => Err(ExprDiag::new("number is not finite", t.start, t.end)),
            },
            Tok::Str(s) => lit(Value::String(s)),
            Tok::True => lit(Value::Bool(true)),
            Tok::False => lit(Value::Bool(false)),
            Tok::Null => lit(Value::Null),
            Tok::Ref(n) => Ok(Expr::new(Kind::Ref(n), t.start, t.end)),
            Tok::Ident(n) => {
                if self.peek().tok == Tok::LParen {
                    self.next();
                    let args = self.args(Tok::RParen)?;
                    let end = self.toks[self.pos - 1].end;
                    Ok(Expr::new(Kind::Call(n, args), t.start, end))
                } else {
                    Ok(Expr::new(Kind::Ident(n), t.start, t.end))
                }
            }
            Tok::LParen => {
                let e = self.expr()?;
                let close = self.expect(Tok::RParen)?;
                Ok(Expr::new(e.kind, t.start, close.end))
            }
            Tok::LBracket => {
                let items = self.args(Tok::RBracket)?;
                let end = self.toks[self.pos - 1].end;
                Ok(Expr::new(Kind::List(items), t.start, end))
            }
            Tok::LBrace => {
                let mut entries = vec![];
                if !self.eat(&Tok::RBrace) {
                    loop {
                        let k = self.expr()?;
                        self.expect(Tok::Colon)?;
                        let v = self.expr()?;
                        entries.push((k, v));
                        if self.eat(&Tok::Comma) {
                            if self.eat(&Tok::RBrace) {
                                break;
                            }
                            continue;
                        }
                        self.expect(Tok::RBrace)?;
                        break;
                    }
                }
                let end = self.toks[self.pos - 1].end;
                Ok(Expr::new(Kind::Map(entries), t.start, end))
            }
            other => Err(ExprDiag::new(format!("unexpected {}", describe(&other)), t.start, t.end)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn show(e: &Expr) -> String {
        match &e.kind {
            Kind::Lit(v) => v.to_string(),
            Kind::Ref(n) => format!("${n}"),
            Kind::Ident(n) => n.clone(),
            Kind::Select(a, f) | Kind::Variant { of: a, name: f, .. } => format!("{}.{f}", show(a)),
            Kind::Index(a, b) => format!("{}[{}]", show(a), show(b)),
            Kind::Call(n, args) => format!("{n}({})", args.iter().map(show).collect::<Vec<_>>().join(", ")),
            Kind::Method(t, n, args) => {
                format!("{}.{n}({})", show(t), args.iter().map(show).collect::<Vec<_>>().join(", "))
            }
            Kind::Unary(op, a) => format!("({op:?} {})", show(a)),
            Kind::Binary(op, a, b) => format!("({} {op:?} {})", show(a), show(b)),
            Kind::And(a, b) => format!("({} && {})", show(a), show(b)),
            Kind::Or(a, b) => format!("({} || {})", show(a), show(b)),
            Kind::Coalesce(a, b) => format!("({} ?? {})", show(a), show(b)),
            Kind::Cond(a, b, c) => format!("({} ? {} : {})", show(a), show(b), show(c)),
            Kind::List(items) => format!("[{}]", items.iter().map(show).collect::<Vec<_>>().join(", ")),
            Kind::Map(es) => format!(
                "{{{}}}",
                es.iter().map(|(k, v)| format!("{}: {}", show(k), show(v))).collect::<Vec<_>>().join(", ")
            ),
            Kind::Macro { kind, target, var, a, b } => format!(
                "{}.{kind:?}({var}, {}{})",
                show(target),
                show(a),
                b.as_ref().map(|b| format!(", {}", show(b))).unwrap_or_default()
            ),
        }
    }

    fn p(s: &str) -> String {
        show(&parse(s).unwrap())
    }

    #[rstest]
    #[case::mul_over_add("1 + 2 * 3", "(1 Add (2 Mul 3))")]
    #[case::and_over_or("$a || $b && $c", "($a || ($b && $c))")]
    #[case::coalesce_over_conditional("$a ?? 1 ? 2 : 3", "(($a ?? 1) ? 2 : 3)")]
    #[case::bang_over_eq("!$x == false", "((Not $x) Eq false)")]
    #[case::word_not_under_eq("not $x == false", "(Not ($x Eq false))")]
    #[case::word_and_or("$a or $b and not $c", "($a || ($b && (Not $c)))")]
    #[case::word_not_over_and("not $a and $b", "((Not $a) && $b)")]
    #[case::negative_literal("-1", "-1")]
    #[case::in_with_trailing_comma("$x in [1, 2,]", "($x In [1, 2])")]
    fn precedence(#[case] src: &str, #[case] expected: &str) {
        assert_eq!(p(src), expected);
    }

    #[rstest]
    #[case::selects_and_compare(
        "$critique.pass && $run.visits.check < 3",
        "($critique.pass && ($run.visits.check Lt 3))"
    )]
    #[case::all_macro("$docs.all(d, size(d.text) > 0)", "$docs.All(d, (size(d.text) Gt 0))")]
    #[case::index_then_select("$m['k'].f", "$m[\"k\"].f")]
    #[case::method_call("$s.startsWith('a')", "$s.startsWith(\"a\")")]
    #[case::has_field("has($a.b)", "has($a.b)")]
    #[case::has_root("has($a)", "has($a)")]
    #[case::first_of("first_of($a, $b)", "first_of($a, $b)")]
    #[case::keyword_field("$a.not.and", "$a.not.and")]
    #[case::map_literal("{'a': 1}", "{\"a\": 1}")]
    fn members_and_macros(#[case] src: &str, #[case] expected: &str) {
        assert_eq!(p(src), expected);
    }

    #[rstest]
    #[case::dangling_operator("1 +")]
    #[case::macro_var_not_ident("$a.all(1, true)")]
    #[case::dangling_not("$a and not")]
    #[case::unclosed_paren("(1")]
    #[case::juxtaposed_literals("1 2")]
    fn errors(#[case] src: &str) {
        assert!(parse(src).is_err());
    }
}
