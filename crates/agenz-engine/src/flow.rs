//! Where a thread goes after a step: `next:` targets and matching cases.

use agenz_expr::{Compiled, Scope};
use agenz_model::json::{compact, json_eq};
use agenz_model::{ErrorKind, MatchOn, Meta, Next, Pattern, RunError, SplitInput, Step, StepId, Target};
use serde_json::Value;

use crate::scope::eval_or_null;

/// A resolved `next`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Move {
    Step(StepId),
    /// `end`, or the end of the last step.
    End,
    /// `inputs[i]`: what branch `i` receives (`split:`); `None` for `next: [a, b]`, where
    /// every branch receives what the step passed on.
    Fork {
        branches: Vec<StepId>,
        join: StepId,
        may_write: Vec<Vec<String>>,
        inputs: Option<Vec<(Value, Meta)>>,
    },
}

fn target_move(t: &Target) -> Move {
    match t {
        Target::Step { step } => Move::Step(step.clone()),
        Target::End => Move::End,
        Target::Parallel { branches, join, may_write, .. } => {
            Move::Fork { branches: branches.clone(), join: join.clone(), may_write: may_write.clone(), inputs: None }
        }
    }
}

/// Follow a step's `next:`. `result` is the step's result (null without one); the
/// cases match `match:` when given. No case matching is a step error.
pub(crate) fn next_move(c: &Compiled, step: &Step, result: &Value, scope: &dyn Scope) -> Result<Move, RunError> {
    match &step.next {
        Next::Default { to } => Ok(to.clone().map(Move::Step).unwrap_or(Move::End)),
        Next::To { target: Target::Parallel { branches, join, may_write, with } } if !with.is_empty() => {
            split_move(c, branches, join, may_write, with, scope)
        }
        Next::To { target } => Ok(target_move(target)),
        Next::Cases { cases } => next_case(c, step, result, scope).map(|i| target_move(&cases[i].target)),
    }
}

/// `split:`: each branch's value, read on the state after the step's save. A null
/// value drops its branch; its `_meta` is the one value it reads, or the least sure of
/// several (certain when it reads none).
fn split_move(
    c: &Compiled,
    branches: &[StepId],
    join: &StepId,
    may_write: &[Vec<String>],
    with: &[SplitInput],
    scope: &dyn Scope,
) -> Result<Move, RunError> {
    let mut kept = (vec![], vec![], vec![]);
    for (i, w) in with.iter().enumerate() {
        let v = eval_or_null(c, &w.value, scope).map_err(RunError::from)?;
        if v.is_null() {
            continue;
        }
        let metas: Vec<Meta> = w
            .roots
            .iter()
            .map(|r| if r == "run" { "run.input" } else { r.as_str() })
            .map(|r| serde_json::from_value(scope.meta(r)).unwrap_or_else(|_| Meta::certain()))
            .collect();
        let meta = match metas.as_slice() {
            [one] => one.clone(),
            [] => Meta::certain(),
            many => Meta { confidence: many.iter().map(|m| m.confidence).fold(1.0, f64::min), ..Meta::default() },
        };
        kept.0.push(branches[i].clone());
        kept.1.push(may_write.get(i).cloned().unwrap_or_default());
        kept.2.push((v, meta));
    }
    Ok(Move::Fork { branches: kept.0, join: join.clone(), may_write: kept.1, inputs: Some(kept.2) })
}

/// The move of case `i` of a step's `next:` cases.
pub(crate) fn case_move(step: &Step, i: usize) -> Option<Move> {
    match &step.next {
        Next::Cases { cases } => cases.get(i).map(|k| target_move(&k.target)),
        _ => None,
    }
}

/// Which of a step's `next:` cases matches (see `next_move`).
pub(crate) fn next_case(c: &Compiled, step: &Step, result: &Value, scope: &dyn Scope) -> Result<usize, RunError> {
    let Next::Cases { cases } = &step.next else {
        return Err(RunError::new(ErrorKind::Internal, "the step has no `next:` cases"));
    };
    let value = match &step.match_on {
        None => result.clone(),
        Some(MatchOn::One(v)) => eval_or_null(c, v, scope).map_err(RunError::from)?,
        Some(MatchOn::Tuple(vs)) => Value::Array(
            vs.iter().map(|v| eval_or_null(c, v, scope)).collect::<Result<_, _>>().map_err(RunError::from)?,
        ),
    };
    cases.iter().position(|k| matches(&k.pattern, &value)).ok_or_else(|| {
        let labels: Vec<&str> = cases.iter().map(|k| k.label.as_str()).collect();
        RunError::new(
            ErrorKind::Eval,
            format!("no case of `next:` matches {} (cases: {})", compact(&value), labels.join(", ")),
        )
    })
}

fn yes_no(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.as_str() {
            "yes" | "true" => Some(true),
            "no" | "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a case pattern matches a value.
pub(crate) fn matches(p: &Pattern, v: &Value) -> bool {
    match p {
        Pattern::Any => true,
        Pattern::Choice(name) => match v {
            Value::String(s) => s == name,
            Value::Object(o) => o.len() == 1 && o.contains_key(name),
            Value::Bool(_) => yes_no(&Value::String(name.clone())) == yes_no(v),
            _ => false,
        },
        Pattern::Other => match v {
            Value::Object(o) => o.get(agenz_model::ask::OTHER).is_some_and(Value::is_string),
            _ => false,
        },
        Pattern::Value(want) => {
            json_eq(want, v)
                || match (yes_no(want), yes_no(v)) {
                    (Some(a), Some(b)) => (want.is_boolean() || v.is_boolean()) && a == b,
                    _ => false,
                }
        }
        Pattern::Tuple(ps) => match v {
            Value::Array(items) => items.len() == ps.len() && ps.iter().zip(items).all(|(p, v)| matches(p, v)),
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use agenz_model::Pattern as P;
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::matches;

    #[rstest]
    #[case::any(P::Any, json!({"x": 1}), true)]
    #[case::unit_choice(P::Choice("approve".into()), json!("approve"), true)]
    #[case::payload_choice(P::Choice("partial".into()), json!({"partial": {"amount": 40}}), true)]
    #[case::other_choice(P::Choice("reject".into()), json!("approve"), false)]
    #[case::category(P::Choice("billing".into()), json!("billing"), true)]
    #[case::other_answer(P::Other, json!({"other": "later"}), true)]
    #[case::other_not_text(P::Other, json!("approve"), false)]
    #[case::yes_bool(P::Value(json!(true)), json!(true), true)]
    #[case::yes_word(P::Value(json!(true)), json!("yes"), true)]
    #[case::no_vs_true(P::Value(json!(false)), json!(true), false)]
    #[case::literal_text(P::Value(json!("gold")), json!("gold"), true)]
    #[case::number_canonical(P::Value(json!(3)), json!(3.0), true)]
    #[case::tuple(P::Tuple(vec![P::Value(json!(false)), P::Any]), json!([false, true]), true)]
    #[case::tuple_mismatch(P::Tuple(vec![P::Value(json!(true)), P::Value(json!(false))]), json!([true, true]), false)]
    #[case::tuple_len(P::Tuple(vec![P::Any]), json!([1, 2]), false)]
    fn patterns(#[case] p: P, #[case] v: Value, #[case] expected: bool) {
        assert_eq!(matches(&p, &v), expected);
    }
}
