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

/// An ask raised in a specific branch of a fork. Displays as `<ask_id>` or `<ask_id>#<branch>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AskKey {
    pub ask: AskId,
    pub branch: Option<u32>,
}

impl AskKey {
    pub fn new(ask: AskId, branch: Option<u32>) -> Self {
        AskKey { ask, branch }
    }
    pub fn parse(s: &str) -> Self {
        if let Some((a, b)) = s.rsplit_once('#')
            && let Ok(n) = b.parse::<u32>()
        {
            return AskKey { ask: AskId::new(a), branch: Some(n) };
        }
        AskKey { ask: AskId::new(s), branch: None }
    }
}

impl fmt::Display for AskKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.branch {
            Some(b) => write!(f, "{}#{}", self.ask, b),
            None => write!(f, "{}", self.ask),
        }
    }
}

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

/// Whether `s` is a valid agent name: `[a-z0-9-]+`.
pub fn is_agent_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn run_id_roundtrip() {
        let id = RunId::new();
        let s = serde_json::to_string(&id).unwrap();
        let back: RunId = serde_json::from_str(&s).unwrap();
        assert_eq!(id, back);
        assert_eq!(id.as_uuid().get_version_num(), 7);
    }

    #[rstest]
    #[case::with_branch("send.input.body.ask#3", "send.input.body.ask", Some(3))]
    #[case::without_branch("handle.on.ask", "handle.on.ask", None)]
    fn ask_key_parse(#[case] input: &str, #[case] ask: &str, #[case] branch: Option<u32>) {
        let k = AskKey::parse(input);
        assert_eq!(k.ask.as_str(), ask);
        assert_eq!(k.branch, branch);
        assert_eq!(k.to_string(), input);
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
