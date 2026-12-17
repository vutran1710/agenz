//! Wire formats. Each protocol module is a pure mapping between engine events, results
//! and errors (from the facade) and the protocol's JSON messages: no I/O, no axum, no
//! knowledge of the run supervisor. Protocol modules never import each other or
//! `routes`; the shared helpers below are plain functions.

pub mod a2a;
pub mod agui;
pub mod problem;
pub mod rest;

/// Unix milliseconds as an ISO 8601 / RFC 3339 UTC timestamp with millisecond precision,
/// e.g. `2026-12-17T10:30:00.000Z`.
pub fn iso8601(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", tod / 3600, (tod / 60) % 60, tod % 60, ms % 1000)
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The text of a JSON value for a text channel: strings as-is, others as compact JSON.
pub fn text_of(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    #[rstest]
    #[case::epoch(0, "1970-01-01T00:00:00.000Z")]
    #[case::millis(1_766_000_000_123, "2025-12-17T19:33:20.123Z")]
    #[case::leap_day(951_782_400_000, "2000-02-29T00:00:00.000Z")]
    #[case::end_of_year(1_767_225_599_999, "2025-12-31T23:59:59.999Z")]
    fn iso8601(#[case] ms: u64, #[case] want: &str) {
        assert_eq!(super::iso8601(ms), want);
    }
}
