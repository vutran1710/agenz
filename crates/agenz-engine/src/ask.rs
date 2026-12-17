//! Human input: building `AskRequest`s and validating answers.

use agenz_expr::{Compiled, Scope};
use agenz_model::json::{compact, json_eq};
use agenz_model::schema::{SchemaMode, record_schema, schema_for};
use agenz_model::types::canonical_set;
use agenz_model::{AskDecl, AskRequest, Choice, ChoiceSource, EvalError, Program, RunId, SelectMode, StepId, Ty};
use serde_json::{Map, Value, json};

/// Build the request for one ask.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_request(
    program: &Program,
    compiled: &Compiled,
    decl: &AskDecl,
    key: String,
    run_id: RunId,
    step: &StepId,
    branch: Option<u32>,
    scope: &dyn Scope,
    deadline_ms: Option<u64>,
) -> Result<AskRequest, EvalError> {
    let question = compiled.render(decl.question.id, scope)?;
    let types = &program.types;
    let choices: Vec<Choice> = match &decl.choices {
        ChoiceSource::Type { name } => match types.sum(name) {
            Some(sum) => sum
                .variants
                .iter()
                .map(|(v, payload)| Choice {
                    value: Value::String(v.clone()),
                    label: v.clone(),
                    description: None,
                    form: payload.as_ref().map(|r| record_schema(types, r, SchemaMode::Standard)),
                })
                .collect(),
            None => vec![],
        },
        ChoiceSource::Expr { expr } => {
            let v = compiled.eval(expr.id, scope)?;
            match v {
                Value::Array(items) => items
                    .into_iter()
                    .map(|it| Choice {
                        label: match &it {
                            Value::String(s) => s.clone(),
                            other => compact(other),
                        },
                        value: it,
                        description: None,
                        form: None,
                    })
                    .collect(),
                Value::Null => vec![],
                other => {
                    return Err(EvalError::Type(format!(
                        "ask choices must be a list, found {}",
                        agenz_model::json::kind_name(&other)
                    )));
                }
            }
        }
    };
    let answer_schema = answer_schema(program, decl, &choices);
    Ok(AskRequest {
        ask_id: decl.id.clone(),
        key,
        run_id,
        step: step.clone(),
        branch,
        hook: decl.via.clone(),
        question,
        choices,
        select: decl.select,
        min: decl.min,
        max: decl.max,
        custom: decl.custom,
        answer_schema,
        deadline_ms,
    })
}

fn answer_schema(program: &Program, decl: &AskDecl, choices: &[Choice]) -> Value {
    let one: Value = match &decl.choices {
        ChoiceSource::Type { .. } => schema_for(&program.types, &decl.choice_ty, SchemaMode::Standard),
        ChoiceSource::Expr { .. } => json!({ "enum": choices.iter().map(|c| c.value.clone()).collect::<Vec<_>>() }),
    };
    let custom = json!({
        "type": "object",
        "properties": { "custom": { "type": "string" } },
        "required": ["custom"],
        "additionalProperties": false
    });
    match decl.select {
        SelectMode::One if decl.custom => json!({ "anyOf": [one, custom] }),
        SelectMode::One => one,
        SelectMode::Many => {
            let mut arr = json!({ "type": "array", "items": one, "uniqueItems": true });
            if decl.min > 0 {
                arr["minItems"] = json!(decl.min);
            }
            if let Some(m) = decl.max {
                arr["maxItems"] = json!(m);
            }
            if decl.custom {
                json!({
                    "type": "object",
                    "properties": { "picked": arr, "custom": { "type": "string" } },
                    "required": ["picked"],
                    "additionalProperties": false
                })
            } else {
                arr
            }
        }
    }
}

fn check_choice(program: &Program, decl: &AskDecl, req: &AskRequest, v: Value) -> Result<Value, String> {
    match &decl.choices {
        ChoiceSource::Type { .. } => program.types.conform(&decl.choice_ty, v).map_err(|e| e.to_string()),
        ChoiceSource::Expr { .. } => {
            if req.choices.iter().any(|c| json_eq(&c.value, &v)) {
                if matches!(decl.choice_ty, Ty::Json) {
                    Ok(v)
                } else {
                    program.types.conform(&decl.choice_ty, v).map_err(|e| e.to_string())
                }
            } else {
                Err(format!("{} is not one of the offered choices", compact(&v)))
            }
        }
    }
}

/// Validate an answer against its ask and the request that was offered. Returns the
/// normalized answer.
pub fn validate_answer(program: &Program, decl: &AskDecl, req: &AskRequest, v: Value) -> Result<Value, String> {
    let custom_only = |v: &Value| -> Option<Result<Value, String>> {
        let Value::Object(o) = v else { return None };
        if o.len() == 1 && o.contains_key("custom") {
            return Some(match o.get("custom") {
                Some(Value::String(_)) if decl.custom => Ok(v.clone()),
                Some(Value::String(_)) => Err("custom answers are not allowed for this question".into()),
                _ => Err("`custom` must be a string".into()),
            });
        }
        None
    };
    match decl.select {
        SelectMode::One => {
            if let Some(r) = custom_only(&v) {
                return r;
            }
            check_choice(program, decl, req, v)
        }
        SelectMode::Many => {
            let (picked, custom) = match v {
                Value::Array(items) => (items, None),
                Value::Object(mut o) if decl.custom => {
                    let picked = match o.remove("picked") {
                        Some(Value::Array(a)) => a,
                        None | Some(Value::Null) => vec![],
                        Some(_) => return Err("`picked` must be a list".into()),
                    };
                    let custom = match o.remove("custom") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => Some(s),
                        Some(_) => return Err("`custom` must be a string".into()),
                    };
                    if let Some(k) = o.keys().next() {
                        return Err(format!("unexpected key `{k}`"));
                    }
                    (picked, custom)
                }
                Value::Object(_) => return Err("expected a list of choices".into()),
                other => {
                    return Err(format!(
                        "expected a list of choices, found {}",
                        agenz_model::json::kind_name(&other)
                    ));
                }
            };
            let mut out = vec![];
            for p in picked {
                out.push(check_choice(program, decl, req, p)?);
            }
            let out = canonical_set(out);
            let n = out.len() as u32 + u32::from(custom.is_some());
            if n < decl.min {
                return Err(format!("pick at least {}", decl.min));
            }
            if let Some(m) = decl.max
                && n > m
            {
                return Err(format!("pick at most {m}"));
            }
            if decl.custom {
                let mut o = Map::new();
                o.insert("picked".into(), Value::Array(out));
                o.insert("custom".into(), custom.map(Value::String).unwrap_or(Value::Null));
                Ok(Value::Object(o))
            } else {
                Ok(Value::Array(out))
            }
        }
    }
}
