//! Questions to people: building `AskRequest`s and checking answers.

use agenz_expr::{Compiled, Scope};
use agenz_model::json::{compact, json_eq};
use agenz_model::schema::{SchemaMode, record_schema, schema_for};
use agenz_model::{
    AskDecl, AskKind, AskRequest, AskSite, Channel, Choice, ChoiceSource, EvalError, PersonDecl, Pick, Program, RunId,
    StepId, Ty, USER, channel_kind,
};
use serde_json::{Map, Value, json};

/// The key `<key>@<person>` when several people are asked, else the key itself.
pub(crate) fn person_keys(decl: &AskDecl, base: &str) -> Vec<(String, String)> {
    let people: Vec<String> = if decl.people.is_empty() { vec![USER.to_string()] } else { decl.people.clone() };
    if people.len() == 1 {
        vec![(people[0].clone(), base.to_string())]
    } else {
        people.into_iter().map(|p| (p.clone(), format!("{base}@{p}"))).collect()
    }
}

/// A prompt step's tool ask, as one call sets it: `pick`, `allow_other`, and free text
/// when the call offers no choices.
pub(crate) fn for_call(decl: &AskDecl, pick: Pick, allow_other: bool, has_choices: bool) -> AskDecl {
    let mut d = decl.clone();
    d.pick = pick;
    d.allow_other = allow_other;
    if !has_choices {
        d.choices = ChoiceSource::Text;
        d.allow_other = false;
    }
    d
}

/// A person from the `ask:` block; the implicit `user` when the agent has none.
pub(crate) fn person(program: &Program, name: &str) -> PersonDecl {
    program.people.get(name).cloned().unwrap_or_else(|| PersonDecl {
        name: name.to_string(),
        channel: Channel { kind: channel_kind::PAUSE.into(), config_src: Value::Null, config: Value::Null },
        implicit: name == USER,
    })
}

fn yes_no() -> Vec<Choice> {
    ["yes", "no"]
        .into_iter()
        .map(|c| Choice { value: Value::String(c.into()), label: c.into(), description: None, form: None })
        .collect()
}

/// The choices offered.
fn choices(
    program: &Program,
    compiled: &Compiled,
    decl: &AskDecl,
    scope: &dyn Scope,
) -> Result<Vec<Choice>, EvalError> {
    let types = &program.types;
    Ok(match &decl.choices {
        ChoiceSource::Type { name } => match types.sum(name) {
            Some(sum) => sum
                .variants
                .iter()
                .map(|(v, payload)| Choice {
                    value: Value::String(v.clone()),
                    // A ready-made step's choices are names: shown in words.
                    label: if decl.site == AskSite::Ready { agenz_model::ready::words(v) } else { v.clone() },
                    description: None,
                    form: payload.as_ref().map(|r| record_schema(types, r, SchemaMode::Standard)),
                })
                .collect(),
            None => vec![],
        },
        ChoiceSource::YesNo => yes_no(),
        ChoiceSource::Text => vec![],
        ChoiceSource::Expr { expr } => match compiled.eval(expr.id, scope)? {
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
        },
    })
}

/// JSON Schema of a valid answer (`07-execution.md`, "Answer shapes").
pub(crate) fn answer_schema(program: &Program, decl: &AskDecl, choices: &[Choice]) -> Value {
    let one: Value = match &decl.choices {
        ChoiceSource::Type { name } => schema_for(&program.types, &Ty::Named(name.clone()), SchemaMode::Standard),
        ChoiceSource::YesNo => json!({"anyOf": [{"enum": ["yes", "no"]}, {"type": "boolean"}]}),
        ChoiceSource::Expr { .. } => json!({ "enum": choices.iter().map(|c| c.value.clone()).collect::<Vec<_>>() }),
        ChoiceSource::Text => json!({ "type": "string" }),
    };
    let other = json!({
        "type": "object",
        "properties": { "other": { "type": "string" } },
        "required": ["other"],
        "additionalProperties": false
    });
    match decl.pick {
        Pick::One if decl.allow_other => json!({ "anyOf": [one, other] }),
        Pick::One => one,
        Pick::Many => {
            let mut arr = json!({ "type": "array", "items": one, "uniqueItems": true });
            if decl.min > 0 {
                arr["minItems"] = json!(decl.min);
            }
            if let Some(m) = decl.max {
                arr["maxItems"] = json!(m);
            }
            let mut props = Map::new();
            props.insert("picked".into(), arr);
            if decl.allow_other {
                props.insert("other".into(), json!({ "type": "string" }));
            }
            json!({
                "type": "object",
                "properties": props,
                "required": ["picked"],
                "additionalProperties": false
            })
        }
    }
}

/// Everything a request needs besides the program.
pub(crate) struct RequestSite<'a> {
    pub key: String,
    pub run_id: RunId,
    pub step: &'a StepId,
    pub to: &'a str,
    pub kind: AskKind,
    pub deadline_ms: Option<u64>,
    /// A ready-made step's question and labels in its `language:`.
    pub translated: Option<&'a Value>,
}

/// Build the request for one person.
pub(crate) fn build_request(
    program: &Program,
    compiled: &Compiled,
    decl: &AskDecl,
    site: RequestSite<'_>,
    scope: &dyn Scope,
) -> Result<AskRequest, EvalError> {
    let own = decl.questions.get(site.to).unwrap_or(&decl.question);
    let mut question = compiled.render(own.id, scope)?;
    let mut choices = choices(program, compiled, decl, scope)?;
    if let Some(t) = site.translated {
        translate(&mut question, &mut choices, t);
    }
    let answer_schema = answer_schema(program, decl, &choices);
    Ok(AskRequest {
        ask_id: decl.id.clone(),
        key: site.key,
        run_id: site.run_id,
        step: site.step.clone(),
        to: site.to.to_string(),
        kind: site.kind,
        question,
        choices,
        pick: decl.pick,
        min: decl.min,
        max: decl.max,
        allow_other: decl.allow_other,
        answer_schema,
        deadline_ms: site.deadline_ms,
    })
}

/// A ready-made step's question in its `language:`: the fixed sentence (the first
/// line) and the choice labels are replaced; the quoted value and the choice values stay.
fn translate(question: &mut String, choices: &mut [Choice], t: &Value) {
    if let Some(q) = t.get("question").and_then(Value::as_str) {
        let rest = question.split_once("\n\n").map(|(_, r)| r.to_string());
        *question = match rest {
            Some(r) => format!("{q}\n\n{r}"),
            None => q.to_string(),
        };
    }
    if let Some(labels) = t.get("labels").and_then(Value::as_array)
        && labels.len() == choices.len()
    {
        for (c, l) in choices.iter_mut().zip(labels) {
            if let Some(l) = l.as_str() {
                c.label = l.to_string();
            }
        }
    }
}

fn yes_no_value(v: &Value) -> Option<bool> {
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

/// One picked choice, normalized: a `one of` value (`"approve"` or `{"partial": {...}}`),
/// a yes/no as a boolean, or one of the offered values.
fn check_choice(program: &Program, decl: &AskDecl, req: &AskRequest, v: Value) -> Result<Value, String> {
    match &decl.choices {
        ChoiceSource::Type { name } => program.types.conform(&Ty::Named(name.clone()), v).map_err(|e| e.to_string()),
        ChoiceSource::YesNo => {
            yes_no_value(&v).map(Value::Bool).ok_or_else(|| format!("expected yes or no, found {}", compact(&v)))
        }
        ChoiceSource::Expr { .. } => {
            if req.choices.iter().any(|c| json_eq(&c.value, &v)) {
                Ok(v)
            } else {
                Err(format!("{} is not one of the offered choices", compact(&v)))
            }
        }
        ChoiceSource::Text => match v {
            Value::String(_) => Ok(v),
            other => Err(format!("expected text, found {}", agenz_model::json::kind_name(&other))),
        },
    }
}

fn other_text(decl: &AskDecl, v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) if decl.allow_other => Ok(s.clone()),
        Value::String(_) => Err("free-text answers (`other`) are not allowed for this question".into()),
        other => Err(format!("`other` must be text, found {}", agenz_model::json::kind_name(other))),
    }
}

/// Check an answer against its ask and the request that was offered: picks come from
/// the offered choices, counts respect `min`/`max`, fields match, and free text needs
/// `allow_other`. Returns the normalized answer: `pick: one` gives the choice (yes/no
/// as a boolean) or `{"other": text}`; `pick: many` gives `{"picked": [...]}` plus
/// `"other"` when given (a bare list is accepted as `picked`).
pub fn validate_answer(program: &Program, decl: &AskDecl, req: &AskRequest, v: Value) -> Result<Value, String> {
    let call;
    let decl = if decl.site == AskSite::Tool {
        call = for_call(decl, req.pick, req.allow_other, !req.choices.is_empty());
        &call
    } else {
        decl
    };
    match decl.pick {
        Pick::One => {
            if let Value::Object(o) = &v
                && o.len() == 1
                && let Some(t) = o.get(agenz_model::ask::OTHER)
                && !matches!(&decl.choices, ChoiceSource::Type { name } if program.types.sum(name).is_some_and(|s| s.variants.contains_key(agenz_model::ask::OTHER)))
            {
                let text = other_text(decl, t)?;
                return Ok(json!({ "other": text }));
            }
            check_choice(program, decl, req, v)
        }
        Pick::Many => {
            let (picked, other) = match v {
                Value::Array(items) => (items, None),
                Value::Object(mut o) => {
                    let picked = match o.remove("picked") {
                        Some(Value::Array(a)) => a,
                        None | Some(Value::Null) => vec![],
                        Some(_) => return Err("`picked` must be a list".into()),
                    };
                    let other = match o.remove(agenz_model::ask::OTHER) {
                        None | Some(Value::Null) => None,
                        Some(t) => Some(other_text(decl, &t)?),
                    };
                    if let Some(k) = o.keys().next() {
                        return Err(format!("unexpected key `{k}`"));
                    }
                    (picked, other)
                }
                other => {
                    return Err(format!(
                        "expected {{\"picked\": [...]}}, found {}",
                        agenz_model::json::kind_name(&other)
                    ));
                }
            };
            let mut out: Vec<Value> = vec![];
            for p in picked {
                let c = check_choice(program, decl, req, p)?;
                if !out.iter().any(|x| json_eq(x, &c)) {
                    out.push(c);
                }
            }
            let n = out.len() as u32 + u32::from(other.is_some());
            if n < decl.min {
                return Err(format!("pick at least {}", decl.min));
            }
            if let Some(m) = decl.max
                && n > m
            {
                return Err(format!("pick at most {m}"));
            }
            let mut o = Map::new();
            o.insert("picked".into(), Value::Array(out));
            if let Some(t) = other {
                o.insert(agenz_model::ask::OTHER.into(), Value::String(t));
            }
            Ok(Value::Object(o))
        }
    }
}

/// Whether a (normalized) confirmation answer says yes.
pub(crate) fn confirmed(v: &Value) -> bool {
    yes_no_value(v).unwrap_or(false)
}
