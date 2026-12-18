//! Tokens of the expression language.

use crate::ExprDiag;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    True,
    False,
    Null,
    In,
    Ident(String),
    /// `$name`
    Ref(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Dot,
    Comma,
    Colon,
    Question,
    Coalesce,
    /// A single `=` (only meaningful in `ask.<person>(...)` named arguments).
    Assign,
    /// `!`
    Not,
    /// The plain word `not`: lower precedence than `!` (it negates a whole comparison).
    NotWord,
    Minus,
    Plus,
    Star,
    Slash,
    Percent,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub start: usize,
    pub end: usize,
}

pub fn lex(src: &str) -> Result<Vec<Token>, ExprDiag> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let single = |t: Tok, n: usize| (t, n);
        let (tok, len) = match c {
            b'(' => single(Tok::LParen, 1),
            b')' => single(Tok::RParen, 1),
            b'[' => single(Tok::LBracket, 1),
            b']' => single(Tok::RBracket, 1),
            b'{' => single(Tok::LBrace, 1),
            b'}' => single(Tok::RBrace, 1),
            b',' => single(Tok::Comma, 1),
            b':' => single(Tok::Colon, 1),
            b'+' => single(Tok::Plus, 1),
            b'-' => single(Tok::Minus, 1),
            b'*' => single(Tok::Star, 1),
            b'/' => single(Tok::Slash, 1),
            b'%' => single(Tok::Percent, 1),
            b'?' if b.get(i + 1) == Some(&b'?') => single(Tok::Coalesce, 2),
            b'?' => single(Tok::Question, 1),
            b'!' if b.get(i + 1) == Some(&b'=') => single(Tok::Ne, 2),
            b'!' => single(Tok::Not, 1),
            b'=' if b.get(i + 1) == Some(&b'=') => single(Tok::Eq, 2),
            b'=' => single(Tok::Assign, 1),
            b'<' if b.get(i + 1) == Some(&b'=') => single(Tok::Le, 2),
            b'<' => single(Tok::Lt, 1),
            b'>' if b.get(i + 1) == Some(&b'=') => single(Tok::Ge, 2),
            b'>' => single(Tok::Gt, 1),
            b'&' if b.get(i + 1) == Some(&b'&') => single(Tok::And, 2),
            b'|' if b.get(i + 1) == Some(&b'|') => single(Tok::Or, 2),
            b'.' if !b.get(i + 1).is_some_and(u8::is_ascii_digit) => single(Tok::Dot, 1),
            b'$' => {
                let mut j = i + 1;
                if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'_') {
                    j += 1;
                    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                        j += 1;
                    }
                    (Tok::Ref(src[i + 1..j].to_string()), j - i)
                } else {
                    return Err(ExprDiag::new("`$` must be followed by a name", start, start + 1));
                }
            }
            b'"' | b'\'' => {
                let (s, n) = lex_string(src, i, false)?;
                (Tok::Str(s), n)
            }
            b'r' | b'R' if matches!(b.get(i + 1), Some(b'"' | b'\'')) => {
                let (s, n) = lex_string(src, i + 1, true)?;
                (Tok::Str(s), n + 1)
            }
            c if c.is_ascii_digit() || c == b'.' => lex_number(src, i)?,
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                let word = &src[i..j];
                let t = match word {
                    "true" => Tok::True,
                    "false" => Tok::False,
                    "null" => Tok::Null,
                    "in" => Tok::In,
                    // Plain-word operators (spec "Conditions").
                    "not" => Tok::NotWord,
                    "and" => Tok::And,
                    "or" => Tok::Or,
                    w => Tok::Ident(w.to_string()),
                };
                (t, j - i)
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                return Err(ExprDiag::new(format!("unexpected character `{ch}`"), start, start + ch.len_utf8()));
            }
        };
        i += len;
        out.push(Token { tok, start, end: i });
    }
    out.push(Token { tok: Tok::Eof, start: src.len(), end: src.len() });
    Ok(out)
}

fn lex_number(src: &str, i: usize) -> Result<(Tok, usize), ExprDiag> {
    let b = src.as_bytes();
    let mut j = i;
    if b[j] == b'0' && matches!(b.get(j + 1), Some(b'x' | b'X')) {
        j += 2;
        let s = j;
        while j < b.len() && b[j].is_ascii_hexdigit() {
            j += 1;
        }
        let v = i64::from_str_radix(&src[s..j], 16).map_err(|_| ExprDiag::new("invalid hex literal", i, j))?;
        if j < b.len() && matches!(b[j], b'u' | b'U') {
            j += 1;
        }
        return Ok((Tok::Int(v), j - i));
    }
    let mut is_float = false;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j < b.len() && b[j] == b'.' && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
        is_float = true;
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    }
    if j < b.len() && matches!(b[j], b'e' | b'E') {
        let mut k = j + 1;
        if k < b.len() && matches!(b[k], b'+' | b'-') {
            k += 1;
        }
        if k < b.len() && b[k].is_ascii_digit() {
            is_float = true;
            j = k;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
        }
    }
    let text = &src[i..j];
    if is_float {
        let v: f64 = text.parse().map_err(|_| ExprDiag::new("invalid number", i, j))?;
        Ok((Tok::Float(v), j - i))
    } else {
        let v: i64 = text.parse().map_err(|_| ExprDiag::new("integer literal out of range", i, j))?;
        if j < b.len() && matches!(b[j], b'u' | b'U') {
            j += 1;
        }
        Ok((Tok::Int(v), j - i))
    }
}

/// Lex a quoted string starting at the quote at `i`. Returns the value and byte length.
fn lex_string(src: &str, i: usize, raw: bool) -> Result<(String, usize), ExprDiag> {
    let b = src.as_bytes();
    let q = b[i];
    let triple = b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q);
    let mut j = if triple { i + 3 } else { i + 1 };
    let mut out = String::new();
    loop {
        if j >= b.len() {
            return Err(ExprDiag::new("unterminated string", i, src.len()));
        }
        if triple {
            if b[j] == q && b.get(j + 1) == Some(&q) && b.get(j + 2) == Some(&q) {
                return Ok((out, j + 3 - i));
            }
        } else if b[j] == q {
            return Ok((out, j + 1 - i));
        } else if b[j] == b'\n' {
            return Err(ExprDiag::new("newline in string", i, j));
        }
        if b[j] == b'\\' && !raw {
            let e = *b.get(j + 1).ok_or_else(|| ExprDiag::new("unterminated escape", j, j + 1))?;
            j += 2;
            match e {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'a' => out.push('\u{07}'),
                b'b' => out.push('\u{08}'),
                b'f' => out.push('\u{0c}'),
                b'v' => out.push('\u{0b}'),
                b'\\' => out.push('\\'),
                b'\'' => out.push('\''),
                b'"' => out.push('"'),
                b'`' => out.push('`'),
                b'?' => out.push('?'),
                b'x' | b'u' | b'U' => {
                    let n = match e {
                        b'x' => 2,
                        b'u' => 4,
                        _ => 8,
                    };
                    let hex = src.get(j..j + n).ok_or_else(|| ExprDiag::new("short escape", j, src.len()))?;
                    let cp = u32::from_str_radix(hex, 16).map_err(|_| ExprDiag::new("invalid escape", j, j + n))?;
                    out.push(char::from_u32(cp).ok_or_else(|| ExprDiag::new("invalid code point", j, j + n))?);
                    j += n;
                }
                b'0'..=b'7' => {
                    let oct = src.get(j - 1..j + 2).ok_or_else(|| ExprDiag::new("short octal escape", j, src.len()))?;
                    let cp =
                        u32::from_str_radix(oct, 8).map_err(|_| ExprDiag::new("invalid octal escape", j, j + 2))?;
                    out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                    j += 2;
                }
                _ => return Err(ExprDiag::new(format!("unknown escape `\\{}`", e as char), j - 2, j)),
            }
            continue;
        }
        let ch = src[j..].chars().next().expect("char");
        out.push(ch);
        j += ch.len_utf8();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn toks(s: &str) -> Vec<Tok> {
        lex(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn basics() {
        assert_eq!(
            toks("$a.b >= 3 && !x ?? 'y'"),
            vec![
                Tok::Ref("a".into()),
                Tok::Dot,
                Tok::Ident("b".into()),
                Tok::Ge,
                Tok::Int(3),
                Tok::And,
                Tok::Not,
                Tok::Ident("x".into()),
                Tok::Coalesce,
                Tok::Str("y".into()),
                Tok::Eof
            ]
        );
    }

    #[test]
    fn numbers_and_strings() {
        assert_eq!(
            toks("1.5e2 0x10 \"a\\n\" r'\\d'"),
            vec![Tok::Float(150.0), Tok::Int(16), Tok::Str("a\n".into()), Tok::Str("\\d".into()), Tok::Eof]
        );
    }

    #[rstest]
    #[case::symbols("!$a && $b || $c", vec![Tok::Not, Tok::Ref("a".into()), Tok::And, Tok::Ref("b".into()), Tok::Or, Tok::Ref("c".into()), Tok::Eof])]
    #[case::words("not $a and $b or $c", vec![Tok::NotWord, Tok::Ref("a".into()), Tok::And, Tok::Ref("b".into()), Tok::Or, Tok::Ref("c".into()), Tok::Eof])]
    #[case::word_prefix_is_ident("notes", vec![Tok::Ident("notes".into()), Tok::Eof])]
    fn plain_word_operators(#[case] src: &str, #[case] expected: Vec<Tok>) {
        assert_eq!(toks(src), expected);
    }

    #[rstest]
    #[case::unterminated_string("'abc")]
    #[case::dollar_without_name("$ x")]
    fn errors(#[case] src: &str) {
        assert!(lex(src).is_err());
    }
}
