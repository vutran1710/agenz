//! YAML text to a spanned tree.

use agenz_model::Span;
use saphyr::{LoadableYamlNode, MarkedYamlOwned, ScalarOwned, YamlDataOwned};
use serde_json::{Map, Number, Value};

/// A YAML node with its source span.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Node>),
    /// Entries in source order: (key text, key span, value).
    Map(Vec<(String, Span, Node)>),
}

impl Node {
    pub fn as_str(&self) -> Option<&str> {
        match &self.kind {
            NodeKind::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_map(&self) -> Option<&[(String, Span, Node)]> {
        match &self.kind {
            NodeKind::Map(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_seq(&self) -> Option<&[Node]> {
        match &self.kind {
            NodeKind::Seq(s) => Some(s),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.as_map()?.iter().find(|(k, _, _)| k == key).map(|(_, _, v)| v)
    }
    pub fn key_span(&self, key: &str) -> Option<Span> {
        self.as_map()?.iter().find(|(k, _, _)| k == key).map(|(_, s, _)| *s)
    }
    pub fn is_null(&self) -> bool {
        matches!(self.kind, NodeKind::Null)
    }
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            NodeKind::Null => "null",
            NodeKind::Bool(_) => "a boolean",
            NodeKind::Int(_) => "an integer",
            NodeKind::Float(_) => "a number",
            NodeKind::Str(_) => "a string",
            NodeKind::Seq(_) => "a list",
            NodeKind::Map(_) => "a mapping",
        }
    }
    /// The scalar as text (for keys like `true`, numbers in durations, ...).
    pub fn scalar_text(&self) -> Option<String> {
        match &self.kind {
            NodeKind::Str(s) => Some(s.clone()),
            NodeKind::Int(i) => Some(i.to_string()),
            NodeKind::Float(f) => Some(f.to_string()),
            NodeKind::Bool(b) => Some(b.to_string()),
            NodeKind::Null => Some("null".into()),
            _ => None,
        }
    }
    /// The node as plain JSON.
    pub fn to_json(&self) -> Value {
        match &self.kind {
            NodeKind::Null => Value::Null,
            NodeKind::Bool(b) => Value::Bool(*b),
            NodeKind::Int(i) => Value::Number(Number::from(*i)),
            NodeKind::Float(f) => Number::from_f64(*f).map(Value::Number).unwrap_or(Value::Null),
            NodeKind::Str(s) => Value::String(s.clone()),
            NodeKind::Seq(items) => Value::Array(items.iter().map(Node::to_json).collect()),
            NodeKind::Map(entries) => {
                let mut m = Map::new();
                for (k, _, v) in entries {
                    m.insert(k.clone(), v.to_json());
                }
                Value::Object(m)
            }
        }
    }
}

/// A YAML parse failure.
#[derive(Clone, Debug, PartialEq)]
pub struct YamlError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for YamlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.span.is_known() {
            write!(f, "line {}, column {}: {}", self.span.line, self.span.col, self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for YamlError {}

struct Offsets {
    /// Byte offset of each char index.
    bytes: Vec<u32>,
}

impl Offsets {
    fn new(src: &str) -> Self {
        let mut bytes: Vec<u32> = src.char_indices().map(|(b, _)| b as u32).collect();
        bytes.push(src.len() as u32);
        Offsets { bytes }
    }
    fn byte(&self, char_index: usize) -> u32 {
        self.bytes.get(char_index).copied().unwrap_or_else(|| *self.bytes.last().unwrap_or(&0))
    }
    fn span(&self, from: &saphyr::Marker, to: &saphyr::Marker) -> Span {
        let start = self.byte(from.index());
        let end = self.byte(to.index()).max(start);
        Span { line: from.line() as u32, col: from.col() as u32 + 1, offset: start, len: end - start }
    }
}

/// Parse one YAML document.
pub fn parse(src: &str) -> Result<Node, YamlError> {
    let offs = Offsets::new(src);
    let docs = MarkedYamlOwned::load_from_str(src).map_err(|e| {
        let m = e.marker();
        YamlError {
            message: e.info().to_string(),
            span: Span { line: m.line() as u32, col: m.col() as u32 + 1, offset: offs.byte(m.index()), len: 1 },
        }
    })?;
    match docs.len() {
        0 => Ok(Node { kind: NodeKind::Null, span: Span { line: 1, col: 1, offset: 0, len: 0 } }),
        1 => convert(docs.into_iter().next().expect("one"), &offs),
        _ => Err(YamlError {
            message: "an agent file must contain exactly one YAML document".into(),
            span: Span { line: 1, col: 1, offset: 0, len: 0 },
        }),
    }
}

fn convert(n: MarkedYamlOwned, offs: &Offsets) -> Result<Node, YamlError> {
    let span = offs.span(&n.span.start, &n.span.end);
    let kind = match n.data {
        YamlDataOwned::Value(s) => scalar(s),
        YamlDataOwned::Representation(text, style, _) => {
            // Unresolved scalar: resolve as a YAML 1.2 core-schema plain scalar unless quoted.
            if matches!(style, saphyr::ScalarStyle::Plain) {
                scalar(ScalarOwned::parse_from_cow(text.into()))
            } else {
                NodeKind::Str(text)
            }
        }
        YamlDataOwned::Sequence(items) => {
            NodeKind::Seq(items.into_iter().map(|x| convert(x, offs)).collect::<Result<_, _>>()?)
        }
        YamlDataOwned::Mapping(m) => {
            let mut entries = Vec::with_capacity(m.len());
            for (k, v) in m {
                let kspan = offs.span(&k.span.start, &k.span.end);
                let key = match convert(k, offs)?.scalar_text() {
                    Some(t) => t,
                    None => {
                        return Err(YamlError { message: "mapping keys must be scalars".into(), span: kspan });
                    }
                };
                entries.push((key, kspan, convert(v, offs)?));
            }
            NodeKind::Map(entries)
        }
        YamlDataOwned::Tagged(_, inner) => return convert(*inner, offs),
        YamlDataOwned::Alias(_) => {
            return Err(YamlError { message: "YAML aliases are not supported".into(), span });
        }
        YamlDataOwned::BadValue => {
            return Err(YamlError { message: "invalid YAML value".into(), span });
        }
    };
    Ok(Node { kind, span })
}

fn scalar(s: ScalarOwned) -> NodeKind {
    match s {
        ScalarOwned::Null => NodeKind::Null,
        ScalarOwned::Boolean(b) => NodeKind::Bool(b),
        ScalarOwned::Integer(i) => NodeKind::Int(i),
        ScalarOwned::FloatingPoint(f) => NodeKind::Float(f.into_inner()),
        ScalarOwned::String(s) => NodeKind::Str(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_with_spans() {
        let n = parse("a: 1\nb:\n  - x\n  - 'true'\nc: true\n").unwrap();
        let b = n.get("b").unwrap();
        assert_eq!(b.as_seq().unwrap()[1].kind, NodeKind::Str("true".into()));
        assert_eq!(n.get("c").unwrap().kind, NodeKind::Bool(true));
        assert_eq!(n.key_span("b").unwrap().line, 2);
        assert_eq!(b.as_seq().unwrap()[0].span.line, 3);
    }

    #[test]
    fn duplicate_keys_fail() {
        assert!(parse("a: 1\na: 2\n").is_err());
    }

    #[test]
    fn bool_keys_stringify() {
        let n = parse("cases:\n  true: x\n  false: y\n").unwrap();
        let keys: Vec<&str> = n.get("cases").unwrap().as_map().unwrap().iter().map(|(k, _, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["true", "false"]);
    }
}
