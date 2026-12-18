//! Identifiers.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// Identifies one run. UUID v7, so ids sort by creation time.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(Uuid);

impl RunId {
    pub fn new() -> Self {
        RunId(Uuid::now_v7())
    }
    pub fn from_uuid(u: Uuid) -> Self {
        RunId(u)
    }
    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        Uuid::parse_str(s).map(RunId).map_err(|e| format!("invalid run id `{s}`: {e}"))
    }
}

impl Default for RunId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl fmt::Debug for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RunId({})", self.0.hyphenated())
    }
}

impl std::str::FromStr for RunId {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        RunId::parse(s)
    }
}

impl Serialize for RunId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0.hyphenated())
    }
}

impl<'de> Deserialize<'de> for RunId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        RunId::parse(&s).map_err(serde::de::Error::custom)
    }
}

macro_rules! str_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(Arc<str>);

        impl $name {
            pub fn new(s: impl AsRef<str>) -> Self {
                $name(Arc::from(s.as_ref()))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:?})", stringify!($name), &*self.0)
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                $name::new(s)
            }
        }

        impl From<String> for $name {
            fn from(s: String) -> Self {
                $name(Arc::from(s))
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                &*self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                &*self.0 == *other
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Ok($name::from(String::deserialize(d)?))
            }
        }
    };
}

str_id!(
    /// A step id (`[A-Za-z_][A-Za-z0-9_]*`).
    StepId
);
str_id!(
    /// A stable id of one `ask(...)` site: `<step>.<field path>.ask[.<n>]`.
    AskId
);

/// Digest of a compiled program: `sha256:<hex>`.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct Digest(pub String);

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.0)
    }
}

/// Whether `s` is a valid identifier: `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The most words and characters a declared name may have.
pub const NAME_MAX_WORDS: usize = 3;
pub const NAME_MAX_CHARS: usize = 24;

/// Why `s` is not a valid declared name (a step, field, choice, category, tool or
/// person), or `None`: `snake_case`, starting with a letter, at most 3 words and 24
/// characters.
pub fn name_problem(s: &str) -> Option<String> {
    let snake = s.split('_').all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
        && s.starts_with(|c: char| c.is_ascii_lowercase());
    if !snake {
        return Some(
            "is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter".into(),
        );
    }
    limits(s.split('_').count(), s.len(), "a name")
}

/// Why `s` is not a valid type name, or `None`: PascalCase, at most 3 words and 24
/// characters.
pub fn type_name_problem(s: &str) -> Option<String> {
    let pascal = s.starts_with(|c: char| c.is_ascii_uppercase()) && s.chars().all(|c| c.is_ascii_alphanumeric());
    if !pascal {
        return Some("is not PascalCase: letters and digits, starting with a capital".into());
    }
    limits(s.chars().filter(char::is_ascii_uppercase).count(), s.len(), "a type name")
}

fn limits(words: usize, chars: usize, what: &str) -> Option<String> {
    let rule = format!("{what} is at most {NAME_MAX_WORDS} words and {NAME_MAX_CHARS} characters");
    if words > NAME_MAX_WORDS {
        Some(format!("is {words} words; {rule}"))
    } else if chars > NAME_MAX_CHARS {
        Some(format!("is {chars} characters; {rule}"))
    } else {
        None
    }
}

/// Whether `s` is a valid agent name: `[a-z0-9-]+`.
pub fn is_agent_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::one_word("topic", None)]
    #[case::three_words("out_of_stock", None)]
    #[case::at_24_chars("abcdefghij_klmnopqrst_uv", None)]
    #[case::four_words("not_my_order_today", Some("is 4 words; a name is at most 3 words and 24 characters"))]
    #[case::too_long(
        "abcdefghijklmnopqrstuvwxy",
        Some("is 25 characters; a name is at most 3 words and 24 characters")
    )]
    #[case::uppercase("Topic", Some(NOT_SNAKE))]
    #[case::leading_underscore("_x", Some(NOT_SNAKE))]
    #[case::double_underscore("a__b", Some(NOT_SNAKE))]
    #[case::dash("bill-leader", Some(NOT_SNAKE))]
    fn name_rule(#[case] name: &str, #[case] problem: Option<&str>) {
        assert_eq!(name_problem(name).as_deref(), problem);
    }

    const NOT_SNAKE: &str =
        "is not snake_case: lowercase letters and digits, words joined by `_`, starting with a letter";

    #[rstest]
    #[case::pascal("RefundRequest", None)]
    #[case::single_letter("L", None)]
    #[case::four_words("RefundRequestForOrder", Some("is 4 words; a type name is at most 3 words and 24 characters"))]
    #[case::snake("refund_request", Some("is not PascalCase: letters and digits, starting with a capital"))]
    fn type_name_rule(#[case] name: &str, #[case] problem: Option<&str>) {
        assert_eq!(type_name_problem(name).as_deref(), problem);
    }

    #[test]
    fn run_id_roundtrip() {
        let id = RunId::new();
        let s = serde_json::to_string(&id).unwrap();
        let back: RunId = serde_json::from_str(&s).unwrap();
        assert_eq!(id, back);
        assert_eq!(id.as_uuid().get_version_num(), 7);
    }

    #[rstest]
    #[case::alnum_underscore("a_b1", true)]
    #[case::leading_underscore("_x", true)]
    #[case::leading_digit("1a", false)]
    #[case::hyphen("a-b", false)]
    fn idents(#[case] s: &str, #[case] expected: bool) {
        assert_eq!(is_ident(s), expected);
    }

    #[rstest]
    #[case::kebab_case("support-answer", true)]
    #[case::uppercase("Support", false)]
    fn agent_names(#[case] s: &str, #[case] expected: bool) {
        assert_eq!(is_agent_name(s), expected);
    }
}
