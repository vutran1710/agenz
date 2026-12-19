//! A step's result `_meta`: its own rating combined with the confidence of what it read.

use agenz_model::{Combine, ErrorKind, RunError};
use serde_json::Value;

/// `min`, `max` or `avg` over the step's own rating (when it has one) and the
/// confidence of each value it read; 1 when there is nothing to combine.
pub(crate) fn combine(c: &Combine, own: Option<f64>, reads: &[f64]) -> f64 {
    let all: Vec<f64> = own.into_iter().chain(reads.iter().copied()).collect();
    if all.is_empty() {
        return 1.0;
    }
    match c {
        Combine::Max => all.iter().copied().fold(0.0, f64::max),
        Combine::Avg => all.iter().sum::<f64>() / all.len() as f64,
        Combine::Fixed(x) => *x,
        Combine::Min | Combine::Expr(_) => all.iter().copied().fold(1.0, f64::min),
    }
}

/// What a `meta.confidence` expression gave, checked: a number from 0 to 1.
pub(crate) fn checked(v: &Value) -> Result<f64, RunError> {
    match v.as_f64() {
        Some(n) if (0.0..=1.0).contains(&n) => Ok(n),
        _ => Err(RunError::new(
            ErrorKind::Eval,
            format!("`meta.confidence` gave {v}; it must be a number from 0 to 1"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::min_with_own(Combine::Min, Some(0.8), vec![0.3, 0.9], 0.3)]
    #[case::max(Combine::Max, Some(0.2), vec![0.3, 0.9], 0.9)]
    #[case::avg(Combine::Avg, None, vec![0.4, 0.8], 0.6)]
    #[case::nothing_read(Combine::Min, None, vec![], 1.0)]
    #[case::only_own(Combine::Avg, Some(0.7), vec![], 0.7)]
    #[case::fixed(Combine::Fixed(0.25), Some(0.9), vec![0.1], 0.25)]
    fn combines(#[case] c: Combine, #[case] own: Option<f64>, #[case] reads: Vec<f64>, #[case] want: f64) {
        assert!((combine(&c, own, &reads) - want).abs() < 1e-9);
    }

    #[rstest]
    #[case::ok(json!(0.5), true)]
    #[case::too_high(json!(1.5), false)]
    #[case::text(json!("high"), false)]
    fn checks(#[case] v: Value, #[case] ok: bool) {
        assert_eq!(checked(&v).is_ok(), ok);
    }
}
