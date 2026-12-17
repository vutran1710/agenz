//! Durations written as `500ms`, `30s`, `5m`, `2h`, `7d`.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A duration that (de)serializes in Agenz's text form.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Dur(pub Duration);

impl Dur {
    pub const fn from_millis(ms: u64) -> Self {
        Dur(Duration::from_millis(ms))
    }
    pub const fn from_secs(s: u64) -> Self {
        Dur(Duration::from_secs(s))
    }
    pub fn as_millis(&self) -> u64 {
        self.0.as_millis().min(u64::MAX as u128) as u64
    }
    pub fn duration(&self) -> Duration {
        self.0
    }

    /// Parse `<int><unit>` where unit is `ms`, `s`, `m`, `h` or `d`. Compound forms
    /// such as `1m30s` are accepted too.
    pub fn parse(s: &str) -> Result<Dur, String> {
        let t = s.trim();
        if t.is_empty() {
            return Err("empty duration".into());
        }
        let bytes = t.as_bytes();
        let mut i = 0;
        let mut total: u128 = 0;
        while i < bytes.len() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if start == i {
                return Err(format!("invalid duration `{s}`: expected a number"));
            }
            let n: u128 = t[start..i].parse().map_err(|_| format!("invalid duration `{s}`"))?;
            let ustart = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let unit_ms: u128 = match &t[ustart..i] {
                "ms" => 1,
                "s" => 1_000,
                "m" => 60_000,
                "h" => 3_600_000,
                "d" => 86_400_000,
                "" => return Err(format!("invalid duration `{s}`: missing unit (ms, s, m, h, d)")),
                u => return Err(format!("invalid duration `{s}`: unknown unit `{u}`")),
            };
            total = total
                .checked_add(n.checked_mul(unit_ms).ok_or_else(|| format!("duration `{s}` overflows"))?)
                .ok_or_else(|| format!("duration `{s}` overflows"))?;
        }
        if total > u64::MAX as u128 {
            return Err(format!("duration `{s}` overflows"));
        }
        Ok(Dur(Duration::from_millis(total as u64)))
    }
}

impl From<Duration> for Dur {
    fn from(d: Duration) -> Self {
        Dur(d)
    }
}

impl fmt::Display for Dur {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.as_millis();
        if ms == 0 {
            return f.write_str("0s");
        }
        for (unit, size) in [("d", 86_400_000u64), ("h", 3_600_000), ("m", 60_000), ("s", 1_000)] {
            if ms % size == 0 {
                return write!(f, "{}{}", ms / size, unit);
            }
        }
        write!(f, "{ms}ms")
    }
}

impl fmt::Debug for Dur {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Dur({self})")
    }
}

impl std::str::FromStr for Dur {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Dur::parse(s)
    }
}

impl Serialize for Dur {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Dur {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Dur::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::millis("500ms", 500)]
    #[case::seconds("30s", 30_000)]
    #[case::minutes("5m", 300_000)]
    #[case::hours("2h", 7_200_000)]
    #[case::days("7d", 604_800_000)]
    #[case::compound("1m30s", 90_000)]
    fn parse_units(#[case] input: &str, #[case] millis: u64) {
        assert_eq!(Dur::parse(input).unwrap().as_millis(), millis);
    }

    #[rstest]
    #[case::missing_unit("10")]
    #[case::unknown_unit("1y")]
    #[case::empty("")]
    fn parse_rejects(#[case] input: &str) {
        assert!(Dur::parse(input).is_err());
    }

    #[rstest]
    #[case::millis("500ms", "500ms")]
    #[case::seconds("30s", "30s")]
    #[case::minutes("5m", "5m")]
    #[case::hours("2h", "2h")]
    #[case::days("7d", "7d")]
    #[case::non_whole_seconds("1500ms", "1500ms")]
    #[case::normalizes_to_larger_unit("60s", "1m")]
    fn display_roundtrip(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(Dur::parse(input).unwrap().to_string(), expected);
    }
}
