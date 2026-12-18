//! Templates: minijinja with `$name` references.
//!
//! Inside `{{ }}` and `{% %}` tags, `$name` is rewritten to `__name` (outside string
//! literals). Non-string values render as compact JSON. Filters: `truncate`, `json`,
//! `yaml`, `bullet`.

use serde_json::Value;

/// Whether a string is a template (contains `{{` or `{%`).
pub fn is_template(s: &str) -> bool {
    s.contains("{{") || s.contains("{%")
}

/// Rewrite `$name` to `__name` inside template tags. Returns the rewritten source and the
/// byte offsets (in the original) of each rewritten reference.
pub fn rewrite(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len() + 8);
    let mut i = 0;
    let mut in_tag: Option<u8> = None; // b'}' for {{ }}, b'%' for {% %}, b'#' for comments
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        match in_tag {
            None => {
                if c == b'{' && matches!(b.get(i + 1), Some(b'{' | b'%' | b'#')) {
                    let kind = b[i + 1];
                    in_tag = Some(if kind == b'{' { b'}' } else { kind });
                    out.push_str(&src[i..i + 2]);
                    i += 2;
                    continue;
                }
            }
            Some(close) => {
                if let Some(q) = quote {
                    if c == b'\\' && i + 1 < b.len() {
                        out.push_str(&src[i..i + 2]);
                        i += 2;
                        continue;
                    }
                    if c == q {
                        quote = None;
                    }
                } else if close != b'#' && (c == b'"' || c == b'\'') {
                    quote = Some(c);
                } else if c == close && b.get(i + 1) == Some(&b'}') {
                    in_tag = None;
                    out.push_str(&src[i..i + 2]);
                    i += 2;
                    continue;
                } else if close != b'#'
                    && c == b'$'
                    && b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'_')
                {
                    out.push_str("__");
                    i += 1;
                    continue;
                }
            }
        }
        let ch = src[i..].chars().next().expect("char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Replace every whole occurrence of the reference path `path` (e.g. `__refund.approve`)
/// in rewritten template text with `with`. A match must not be part of a longer name
/// or path.
pub fn replace_path(src: &str, path: &str, with: &str) -> String {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find(path) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + path.len()..].chars().next();
        let whole =
            !before.is_some_and(|c| ident(c) || c == '.') && !after.is_some_and(|c| ident(c) || c == '.' || c == '(');
        out.push_str(&rest[..i]);
        out.push_str(if whole { with } else { path });
        rest = &rest[i + path.len()..];
    }
    out.push_str(rest);
    out
}

/// Like [`replace_path`], but also replaces `path` where a longer path continues it:
/// `__refund.partial` in `__refund.partial.amount`.
pub fn replace_path_prefix(src: &str, path: &str, with: &str) -> String {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find(path) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + path.len()..].chars().next();
        let whole = !before.is_some_and(|c| ident(c) || c == '.') && !after.is_some_and(|c| ident(c) || c == '(');
        out.push_str(&rest[..i]);
        out.push_str(if whole { with } else { path });
        rest = &rest[i + path.len()..];
    }
    out.push_str(rest);
    out
}

/// Cut text to at most `n` characters, ending with `…` when cut.
pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Render a JSON value as block YAML.
pub fn to_yaml(v: &Value) -> String {
    let mut out = String::new();
    emit_yaml(v, 0, &mut out, true);
    while out.ends_with('\n') {
        out.pop();
    }
    out
}

fn yaml_scalar(s: &str) -> String {
    let needs_quote = s.is_empty()
        || s.trim() != s
        || s.contains(": ")
        || s.contains(" #")
        || s.contains('\n')
        || s.ends_with(':')
        || s.starts_with(|c: char| "-?:,[]{}#&*!|>'\"%@`".contains(c))
        || matches!(
            s,
            "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off" | "True" | "False" | "Null" | "NULL"
        )
        || s.parse::<f64>().is_ok();
    if needs_quote { serde_json::to_string(s).unwrap_or_default() } else { s.to_string() }
}

fn emit_yaml(v: &Value, indent: usize, out: &mut String, top: bool) {
    let pad = " ".repeat(indent);
    match v {
        Value::Array(items) if !items.is_empty() => {
            if !top {
                out.push('\n');
            }
            for it in items {
                out.push_str(&pad);
                out.push_str("- ");
                match it {
                    Value::Object(o) if !o.is_empty() => {
                        let mut first = true;
                        for (k, val) in o {
                            if !first {
                                out.push_str(&pad);
                                out.push_str("  ");
                            }
                            first = false;
                            out.push_str(&yaml_scalar(k));
                            out.push(':');
                            emit_value_after_key(val, indent + 4, out);
                        }
                    }
                    other => {
                        emit_inline_or_block(other, indent + 2, out);
                    }
                }
            }
        }
        Value::Object(o) if !o.is_empty() => {
            if !top {
                out.push('\n');
            }
            for (k, val) in o {
                out.push_str(&pad);
                out.push_str(&yaml_scalar(k));
                out.push(':');
                emit_value_after_key(val, indent + 2, out);
            }
        }
        other => {
            out.push_str(&scalar_text(other));
            out.push('\n');
        }
    }
}

fn emit_value_after_key(v: &Value, indent: usize, out: &mut String) {
    match v {
        Value::Array(a) if !a.is_empty() => emit_yaml(v, indent, out, false),
        Value::Object(o) if !o.is_empty() => emit_yaml(v, indent, out, false),
        other => {
            out.push(' ');
            out.push_str(&scalar_text(other));
            out.push('\n');
        }
    }
}

fn emit_inline_or_block(v: &Value, indent: usize, out: &mut String) {
    match v {
        Value::Array(a) if !a.is_empty() => emit_yaml(v, indent, out, false),
        other => {
            out.push_str(&scalar_text(other));
            out.push('\n');
        }
    }
}

fn scalar_text(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => yaml_scalar(s),
        Value::Array(_) => "[]".into(),
        Value::Object(_) => "{}".into(),
    }
}

/// Render a list as `- item` lines (strings as-is, others as compact JSON).
pub fn to_bullets(v: &Value) -> String {
    let item = |x: &Value| match x {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match v {
        Value::Array(items) => items.iter().map(|x| format!("- {}", item(x))).collect::<Vec<_>>().join("\n"),
        Value::Null => String::new(),
        other => format!("- {}", item(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use serde_json::json;

    #[rstest]
    #[case::text_outside_tags("Hi $name {{ $name }}", "Hi $name {{ __name }}")]
    #[case::statement_tag("{% for d in $docs %}{{ d }}{% endfor %}", "{% for d in __docs %}{{ d }}{% endfor %}")]
    #[case::string_literal_in_tag("{{ '$x' ~ $y }}", "{{ '$x' ~ __y }}")]
    #[case::comment_and_tight_tag("{# $x #}{{$a.b}}", "{# $x #}{{__a.b}}")]
    #[case::dollar_amount("cost $5 {{ $p }}", "cost $5 {{ __p }}")]
    fn rewrites_inside_tags_only(#[case] src: &str, #[case] expected: &str) {
        assert_eq!(rewrite(src), expected);
    }

    #[rstest]
    #[case::nested_object(
        json!({"a": 1, "b": ["x", "y"], "c": {"d": "e: f"}, "g": []}),
        "a: 1\nb:\n  - x\n  - y\nc:\n  d: \"e: f\"\ng: []"
    )]
    #[case::list_of_objects(json!([{"a": 1, "b": 2}]), "- a: 1\n  b: 2")]
    fn yaml_output(#[case] v: Value, #[case] expected: &str) {
        assert_eq!(to_yaml(&v), expected);
    }

    #[test]
    fn bullets() {
        assert_eq!(to_bullets(&json!(["a", 1, {"k": true}])), "- a\n- 1\n- {\"k\":true}");
    }
}
