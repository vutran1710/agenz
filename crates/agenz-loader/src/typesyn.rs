//! Type syntax: `string`, `T?`, `list<T>`, `map<K, R>`, `{ a: T }`, `Name`, and sum
//! declarations `A | B { x: T }`.

/// A parsed, unresolved type.
#[derive(Clone, Debug, PartialEq)]
pub enum TypeExpr {
    Name(String),
    Generic(String, Vec<TypeExpr>),
    Optional(Box<TypeExpr>),
    Record(Vec<(String, TypeExpr)>),
}

/// One alternative of a sum declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub name: String,
    pub payload: Option<Vec<(String, TypeExpr)>>,
}

#[derive(Clone, Debug, PartialEq)]
enum T {
    Ident(String),
    Lt,
    Gt,
    Comma,
    Colon,
    LBrace,
    RBrace,
    Question,
    Bar,
}

fn tokenize(s: &str) -> Result<Vec<T>, String> {
    let mut out = vec![];
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            c if c.is_whitespace() => {}
            '<' => out.push(T::Lt),
            '>' => out.push(T::Gt),
            ',' => out.push(T::Comma),
            ':' => out.push(T::Colon),
            '{' => out.push(T::LBrace),
            '}' => out.push(T::RBrace),
            '?' => out.push(T::Question),
            '|' => out.push(T::Bar),
            c if c.is_ascii_alphabetic() || c == '_' => {
                let st = i;
                while i + 1 < cs.len() && (cs[i + 1].is_ascii_alphanumeric() || cs[i + 1] == '_') {
                    i += 1;
                }
                out.push(T::Ident(cs[st..=i].iter().collect()));
            }
            '#' => break,
            other => return Err(format!("unexpected `{other}` in type `{s}`")),
        }
        i += 1;
    }
    Ok(out)
}

struct P {
    toks: Vec<T>,
    pos: usize,
    src: String,
}

impl P {
    fn peek(&self) -> Option<&T> {
        self.toks.get(self.pos)
    }
    fn next(&mut self) -> Option<T> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }
    fn expect(&mut self, t: T, what: &str) -> Result<(), String> {
        match self.next() {
            Some(x) if x == t => Ok(()),
            _ => Err(format!("expected {what} in type `{}`", self.src)),
        }
    }
    fn ty(&mut self) -> Result<TypeExpr, String> {
        let mut t = match self.next() {
            Some(T::Ident(n)) => {
                if self.peek() == Some(&T::Lt) {
                    self.next();
                    let mut args = vec![self.ty()?];
                    while self.peek() == Some(&T::Comma) {
                        self.next();
                        args.push(self.ty()?);
                    }
                    self.expect(T::Gt, "`>`")?;
                    TypeExpr::Generic(n, args)
                } else {
                    TypeExpr::Name(n)
                }
            }
            Some(T::LBrace) => TypeExpr::Record(self.fields()?),
            _ => return Err(format!("expected a type in `{}`", self.src)),
        };
        while self.peek() == Some(&T::Question) {
            self.next();
            t = TypeExpr::Optional(Box::new(t));
        }
        Ok(t)
    }
    /// After `{`: `a: T, b: U }`.
    fn fields(&mut self) -> Result<Vec<(String, TypeExpr)>, String> {
        let mut out = vec![];
        if self.peek() == Some(&T::RBrace) {
            self.next();
            return Ok(out);
        }
        loop {
            let name = match self.next() {
                Some(T::Ident(n)) => n,
                _ => return Err(format!("expected a field name in `{}`", self.src)),
            };
            self.expect(T::Colon, "`:`")?;
            let t = self.ty()?;
            if out.iter().any(|(n, _)| *n == name) {
                return Err(format!("duplicate field `{name}` in `{}`", self.src));
            }
            out.push((name, t));
            match self.next() {
                Some(T::Comma) => {
                    if self.peek() == Some(&T::RBrace) {
                        self.next();
                        return Ok(out);
                    }
                }
                Some(T::RBrace) => return Ok(out),
                _ => return Err(format!("expected `,` or `}}` in `{}`", self.src)),
            }
        }
    }
}

/// Parse a type.
pub fn parse_type(s: &str) -> Result<TypeExpr, String> {
    let toks = tokenize(s)?;
    let mut p = P { toks, pos: 0, src: s.trim().to_string() };
    let t = p.ty()?;
    if p.pos != p.toks.len() {
        return Err(format!("unexpected text after the type in `{}`", s.trim()));
    }
    Ok(t)
}

/// Whether a type declaration string is a sum (contains a top-level `|` or is a single
/// capitalized-or-not identifier with optional payload).
pub fn parse_sum(s: &str) -> Result<Vec<Variant>, String> {
    let toks = tokenize(s)?;
    let mut p = P { toks, pos: 0, src: s.trim().to_string() };
    let mut out: Vec<Variant> = vec![];
    if p.peek() == Some(&T::Bar) {
        p.next();
    }
    loop {
        let name = match p.next() {
            Some(T::Ident(n)) => n,
            _ => return Err(format!("expected a variant name in `{}`", p.src)),
        };
        let payload = if p.peek() == Some(&T::LBrace) {
            p.next();
            Some(p.fields()?)
        } else {
            None
        };
        if out.iter().any(|v| v.name == name) {
            return Err(format!("duplicate variant `{name}`"));
        }
        out.push(Variant { name, payload });
        match p.next() {
            None => return Ok(out),
            Some(T::Bar) => continue,
            Some(_) => return Err(format!("expected `|` between variants in `{}`", p.src)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::name("string", TypeExpr::Name("string".into()))]
    #[case::nested_generics(
        "map<string, sum<int>>",
        TypeExpr::Generic(
            "map".into(),
            vec![
                TypeExpr::Name("string".into()),
                TypeExpr::Generic("sum".into(), vec![TypeExpr::Name("int".into())])
            ]
        )
    )]
    #[case::record_with_optional_and_generic(
        "{ a: int?, b: list<Doc> }",
        TypeExpr::Record(vec![
            ("a".into(), TypeExpr::Optional(Box::new(TypeExpr::Name("int".into())))),
            ("b".into(), TypeExpr::Generic("list".into(), vec![TypeExpr::Name("Doc".into())])),
        ])
    )]
    fn types(#[case] src: &str, #[case] expected: TypeExpr) {
        assert_eq!(parse_type(src).unwrap(), expected);
    }

    #[rstest]
    #[case::unclosed_generic("list<")]
    #[case::trailing_name("int int")]
    fn type_errors(#[case] src: &str) {
        assert!(parse_type(src).is_err());
    }

    #[test]
    fn sums() {
        let v = parse_sum("billing | tech | other").unwrap();
        assert_eq!(v.len(), 3);
        let v = parse_sum("\n| Approve\n| Reject   { reason: string }\n| Escalate { to: string }\n").unwrap();
        assert_eq!(v[1].name, "Reject");
        assert_eq!(v[1].payload.as_ref().unwrap()[0].0, "reason");
    }

    #[rstest]
    #[case::duplicate_variant("A | A")]
    #[case::missing_separator("A B")]
    fn sum_errors(#[case] src: &str) {
        assert!(parse_sum(src).is_err());
    }
}
