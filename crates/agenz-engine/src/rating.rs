//! A model's rating of its own answer, given in the same call: a typed answer comes as
//! `{answer, confidence}`; a free-text reply ends with a line `confidence: <0..1>`,
//! which is stripped and never streamed.

use agenz_model::{ErrorKind, RunError};
use serde_json::Value;

/// The number of a whole rating line (`confidence: 0.8`, any case), when it is one.
fn rating_line(line: &str) -> Option<f64> {
    let l = line.trim().to_lowercase();
    let n = l.strip_prefix("confidence")?.trim_start().strip_prefix(':')?.trim();
    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
    let ok = match n.split_once('.') {
        Some((i, f)) => (i.is_empty() || i == "0" || i == "1") && digits(f),
        None => n == "0" || n == "1",
    };
    let v: f64 = if ok { n.parse().ok()? } else { return None };
    (0.0..=1.0).contains(&v).then_some(v)
}

/// Whether a line, still streaming in, may yet become a rating line.
fn may_be_rating(line: &str) -> bool {
    let l = line.trim_start().to_lowercase();
    if "confidence:".starts_with(l.trim_end()) {
        return true;
    }
    let Some(rest) = l.strip_prefix("confidence") else { return false };
    let rest = rest.trim_start();
    if rest.is_empty() {
        return true;
    }
    let Some(n) = rest.strip_prefix(':') else { return false };
    let n = n.trim();
    match n.split_once('.') {
        Some((i, f)) => (i.is_empty() || i == "0" || i == "1") && f.bytes().all(|b| b.is_ascii_digit()),
        None => n.is_empty() || n == "0" || n == "1",
    }
}

/// Where the last non-blank line starts and ends, if there is one.
fn last_line(text: &str) -> Option<(usize, usize)> {
    let end = text.trim_end().len();
    if end == 0 {
        return None;
    }
    let start = text[..end].rfind('\n').map_or(0, |i| i + 1);
    Some((start, end))
}

/// Split a closing `confidence: <0..1>` line off a reply: the text before it and the
/// number. No such line, or a number outside 0 to 1: the text unchanged and `None`.
pub(crate) fn split_rating(text: &str) -> (String, Option<f64>) {
    if let Some((start, end)) = last_line(text)
        && let Some(c) = rating_line(&text[start..end])
    {
        let before = text[..start].strip_suffix('\n').unwrap_or(&text[..start]);
        let before = before.strip_suffix('\r').unwrap_or(before);
        return (before.to_string(), Some(c));
    }
    (text.to_string(), None)
}

/// A typed reply `{answer, confidence}`: the answer and the number.
pub(crate) fn unwrap_rated(text: &str) -> Result<(Value, f64), RunError> {
    let bad = |m: String| RunError::new(ErrorKind::InvalidOutput, m);
    let v = crate::llm::parse_json(text).map_err(|e| bad(format!("the reply is not JSON: {e}")))?;
    let Value::Object(mut o) = v else {
        return Err(bad("the reply must be an object with `answer` and `confidence`".into()));
    };
    let c = match o.get("confidence").and_then(Value::as_f64) {
        Some(c) if (0.0..=1.0).contains(&c) => c,
        _ => return Err(bad("`confidence` must be a number from 0 to 1".into())),
    };
    let answer = o.remove("answer").ok_or_else(|| bad("the reply has no `answer`".into()))?;
    Ok((answer, c))
}

/// Holds back a streamed reply's closing rating line, so no token shows it.
#[derive(Default)]
pub(crate) struct TrailerFilter {
    text: String,
    emitted: usize,
}

impl TrailerFilter {
    /// Take the next chunk; give the text safe to show now. Trailing blank lines and a
    /// last line that may yet be a rating (with the newline before it) wait.
    pub(crate) fn push(&mut self, chunk: &str) -> String {
        self.text.push_str(chunk);
        let safe = match last_line(&self.text) {
            None => 0,
            Some((start, end)) if may_be_rating(&self.text[start..end]) => start.saturating_sub(1),
            Some((_, end)) => end,
        };
        if safe <= self.emitted {
            return String::new();
        }
        let out = self.text[self.emitted..safe].to_string();
        self.emitted = safe;
        out
    }

    /// The reply is in: what is left to show of what streamed (nothing when the held
    /// text was the rating, or when nothing streamed). `full` is the whole reply.
    pub(crate) fn finish(self, full: &str) -> String {
        if self.text.is_empty() {
            return String::new();
        }
        let (shown, _) = split_rating(full);
        shown.get(self.emitted..).unwrap_or_default().to_string()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::rated("Hi\nconfidence: 0.8", "Hi", Some(0.8))]
    #[case::any_case_no_space("Hi\nConfidence:0.75 ", "Hi", Some(0.75))]
    #[case::none("Hi", "Hi", None)]
    #[case::out_of_range("Hi\nconfidence: 1.5", "Hi\nconfidence: 1.5", None)]
    #[case::prose("Confidence is key", "Confidence is key", None)]
    #[case::trailing_blank_lines("a\nconfidence: 0.2\n\n", "a", Some(0.2))]
    #[case::one("Yes.\nconfidence: 1", "Yes.", Some(1.0))]
    #[case::leading_dot("Yes.\nconfidence: .5", "Yes.", Some(0.5))]
    fn split_cases(#[case] text: &str, #[case] want: &str, #[case] c: Option<f64>) {
        assert_eq!(split_rating(text), (want.to_string(), c));
    }

    #[rstest]
    #[case::held_back(&["Hel", "lo\nconf", "idence: 0.", "8"], "Hello")]
    #[case::prose_passes(&["Hi\nConfidence is ", "key"], "Hi\nConfidence is key")]
    #[case::plain(&["a\n", "b"], "a\nb")]
    #[case::rating_on_its_own_chunk(&["Done.\n", "confidence: 0.6"], "Done.")]
    #[case::rating_then_more_text(&["a\nconfidence: 0.5\n", "b"], "a\nconfidence: 0.5\nb")]
    #[case::bad_number_shows(&["a\nconfidence: 7"], "a\nconfidence: 7")]
    fn filter_cases(#[case] chunks: &[&str], #[case] want: &str) {
        let mut f = TrailerFilter::default();
        let mut out = String::new();
        for c in chunks {
            out.push_str(&f.push(c));
        }
        out.push_str(&f.finish(&chunks.concat()));
        assert_eq!(out, want);
    }

    /// A gateway that does not stream sends no tokens: nothing is released at the end.
    #[test]
    fn nothing_streamed_nothing_released() {
        assert_eq!(TrailerFilter::default().finish("Done.\nconfidence: 0.6"), "");
        assert_eq!(TrailerFilter::default().finish("Done."), "");
    }

        /// While the rating line streams in, nothing of it shows.
    #[test]
    fn nothing_of_the_rating_shows_early() {
        let mut f = TrailerFilter::default();
        let shown: String = ["Done.\nconfidence: ", "0.6"].iter().map(|c| f.push(c)).collect();
        assert!(!shown.to_lowercase().contains("conf"), "{shown}");
    }

    #[rstest]
    #[case::ok(r#"{"answer": {"ok": true}, "confidence": 0.7}"#, Some((json!({"ok": true}), 0.7)))]
    #[case::fenced("```json\n{\"answer\": 3, \"confidence\": 1}\n```", Some((json!(3), 1.0)))]
    #[case::no_confidence(r#"{"answer": 1}"#, None)]
    #[case::confidence_out_of_range(r#"{"answer": 1, "confidence": 2}"#, None)]
    #[case::no_answer(r#"{"confidence": 0.5}"#, None)]
    #[case::not_json("ok", None)]
    fn unwrap_cases(#[case] text: &str, #[case] want: Option<(Value, f64)>) {
        let got = unwrap_rated(text);
        match want {
            Some(w) => assert_eq!(got.unwrap(), w),
            None => assert_eq!(got.unwrap_err().kind, ErrorKind::InvalidOutput),
        }
    }
}
