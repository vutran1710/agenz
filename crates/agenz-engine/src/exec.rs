//! Executing one non-fork step.

use std::sync::Arc;

use agenz_model::{ErrorKind, Event, HostError, Message, RunError, Step, StepKind, Target, TypeTable, Value, Write};
use agenz_ports::{Cx, StateView};
use indexmap::IndexMap;
use serde_json::Map;
use tokio::time::Instant;

use crate::llm;
use crate::run::Shared;
use crate::scope::{RunScope, eval_value};

/// Where control goes after a step.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Hop {
    To(Target),
    /// No `next`: the run ends (main flow) or the branch finishes.
    Fallthrough,
    /// An `end` step: the run completes with `outputs`.
    Finish(Map<String, Value>),
}

/// A finished step.
#[derive(Clone, Debug)]
pub(crate) struct Done {
    pub value: Value,
    pub writes: Vec<Write>,
    pub hop: Hop,
}

/// What a step can read.
pub(crate) struct StepCtx<'a> {
    pub state: &'a IndexMap<String, Value>,
    /// Branch locals and ask answers bound to their placeholders.
    pub locals: &'a IndexMap<String, Value>,
    pub caller: Option<String>,
}

impl Shared {
    pub(crate) fn with_scope<R>(&self, ctx: &StepCtx, f: impl FnOnce(&RunScope) -> R) -> R {
        let (visits, steps) = self.counters_snapshot();
        let scope = RunScope {
            state: ctx.state,
            fields: &self.inner.program.state,
            input: &self.input,
            run_id: self.run_id.to_string(),
            steps,
            caller: ctx.caller.clone(),
            visits: &visits,
            env: &*self.inner.opts.env,
            locals: ctx.locals,
        };
        f(&scope)
    }
}

fn eval_err(e: agenz_model::EvalError) -> RunError {
    RunError::from(e)
}

/// Call a host tool and check its output against the contract.
pub(crate) async fn host_tool(sh: &Arc<Shared>, name: &str, input: Value, cx: &Cx) -> Result<Value, RunError> {
    let p = &sh.inner.program;
    let span = tracing::info_span!("agenz.host", agenz.step = %cx.step, callback = "tool", tool = name);
    let out = {
        use tracing::Instrument;
        sh.inner.host.call_tool(name, input, cx).instrument(span).await.map_err(RunError::from)?
    };
    match p.tools.get(name) {
        Some(c) => p
            .types
            .conform(&c.output, out)
            .map_err(|e| RunError::from(HostError::InvalidOutput { what: "tool".into(), name: name.into(), error: e })),
        None => Ok(out),
    }
}

fn match_key(v: &Value) -> Option<String> {
    match v {
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(o) if o.len() == 1 => o.keys().next().cloned(),
        _ => None,
    }
}

fn write_output(step: &Step, value: &Value) -> Vec<Write> {
    match step.kind.output() {
        Some(o) => vec![Write::new(o.field.clone(), value.clone())],
        None => vec![],
    }
}

fn next_hop(step: &Step) -> Hop {
    match &step.next {
        Some(t) => Hop::To(t.clone()),
        None => Hop::Fallthrough,
    }
}

/// The value of a mocked or real model reply for a type.
fn conform_reply(types: &TypeTable, ty: Option<&agenz_model::Ty>, v: Value, what: &str) -> Result<Value, RunError> {
    match ty {
        Some(t) => types.conform(t, v).map_err(|e| RunError::new(ErrorKind::InvalidOutput, format!("{what}: {e}"))),
        None => match v {
            Value::String(_) => Ok(v),
            other => Err(RunError::new(
                ErrorKind::InvalidOutput,
                format!("{what}: expected text, found {}", agenz_model::json::kind_name(&other)),
            )),
        },
    }
}

/// Mocked reply for `step`, if mocks are configured. `Err` when mocks are strict and
/// the step has none.
async fn mock_for(sh: &Arc<Shared>, step: &Step) -> Result<Option<crate::MockReply>, RunError> {
    let Some(m) = &sh.inner.opts.mocks else { return Ok(None) };
    let visit = sh.visits_of(step.id.as_str());
    match m.reply(step.id.as_str(), visit) {
        Some(r) => {
            if let Some(d) = r.delay {
                tokio::time::sleep(d).await;
            }
            Ok(Some(r))
        }
        None if m.strict() => Err(RunError::new(
            ErrorKind::Internal,
            format!("step `{}` has no mock (mock it, or set `live: true` to call the model)", step.id),
        )),
        None => Ok(None),
    }
}

/// Execute a step's body. Forks are handled by the run loop.
pub(crate) async fn exec_step(
    sh: &Arc<Shared>,
    step: &Step,
    ctx: &StepCtx<'_>,
    cx: &Cx,
    deadline: Option<Instant>,
) -> Result<Done, RunError> {
    let p = sh.inner.program.clone();
    let c = sh.inner.compiled.clone();
    match &step.kind {
        StepKind::Llm(l) => {
            let model = p
                .models
                .get(&l.model)
                .ok_or_else(|| RunError::new(ErrorKind::Internal, format!("unknown model `{}`", l.model)))?;
            let (system, user) = sh.with_scope(ctx, |s| -> Result<(Option<String>, String), RunError> {
                let system = match &l.system {
                    Some(t) => Some(c.render(t.id, s).map_err(eval_err)?),
                    None => None,
                };
                let prompt = match &l.prompt {
                    Some(t) => Some(c.render(t.id, s).map_err(eval_err)?),
                    None => None,
                };
                let input = match &l.input {
                    Some(v) => Some(eval_value(&c, v, s).map_err(eval_err)?),
                    None => None,
                };
                let text = |v: Value| match v {
                    Value::String(s) => s,
                    other => agenz_model::json::compact(&other),
                };
                let user = match (prompt, input) {
                    (Some(p), Some(i)) => format!("{p}\n\n{}", text(i)),
                    (Some(p), None) => p,
                    (None, Some(i)) => text(i),
                    (None, None) => String::new(),
                };
                Ok((system, user))
            })?;
            let value = match mock_for(sh, step).await? {
                Some(m) => {
                    let v = m.value.map_err(|e| RunError::new(ErrorKind::Gateway, e))?;
                    // A mocked structured reply may be given as JSON text.
                    let v = match (&l.response, v) {
                        (Some(_), Value::String(s)) => llm::parse_json(&s).unwrap_or(Value::String(s)),
                        (_, v) => v,
                    };
                    conform_reply(&p.types, l.response.as_ref(), v, "mocked reply")?
                }
                None => {
                    let mut messages = vec![];
                    if let Some(s) = system {
                        messages.push(Message::system(s));
                    }
                    messages.push(Message::user(user));
                    let text = llm::chat_with_tools(
                        sh,
                        model,
                        messages,
                        &l.tools,
                        l.max_tool_rounds,
                        l.response.as_ref(),
                        cx,
                        deadline,
                    )
                    .await?;
                    match &l.response {
                        Some(t) => {
                            let v = llm::parse_json(&text).map_err(|e| {
                                RunError::new(ErrorKind::InvalidOutput, format!("the model's reply is not JSON: {e}"))
                            })?;
                            conform_reply(&p.types, Some(t), v, "the model's reply")?
                        }
                        None => Value::String(text),
                    }
                }
            };
            Ok(Done { writes: write_output(step, &value), value, hop: next_hop(step) })
        }
        StepKind::Classify(k) => {
            let model = p
                .models
                .get(&k.model)
                .ok_or_else(|| RunError::new(ErrorKind::Internal, format!("unknown model `{}`", k.model)))?;
            let variants: Vec<String> =
                p.types.sum(&k.classes).map(|s| s.variants.keys().cloned().collect()).unwrap_or_default();
            let (class, confidence) = match mock_for(sh, step).await? {
                Some(m) => {
                    let v = m.value.map_err(|e| RunError::new(ErrorKind::Gateway, e))?;
                    match v {
                        Value::String(s) => (s, m.confidence.unwrap_or(1.0)),
                        Value::Object(o) => {
                            let class = o.get("class").and_then(Value::as_str).unwrap_or_default().to_string();
                            let conf = o.get("confidence").and_then(Value::as_f64).or(m.confidence).unwrap_or(1.0);
                            (class, conf)
                        }
                        other => {
                            return Err(RunError::new(
                                ErrorKind::InvalidOutput,
                                format!("mocked class must be a string, found {other}"),
                            ));
                        }
                    }
                }
                None => {
                    let input = sh.with_scope(ctx, |s| eval_value(&c, &k.input, s)).map_err(eval_err)?;
                    let text = match input {
                        Value::String(s) => s,
                        other => agenz_model::json::compact(&other),
                    };
                    let messages =
                        vec![Message::system(llm::classify_system(&k.classes, &k.descriptions)), Message::user(text)];
                    let req = agenz_model::ChatRequest {
                        model: String::new(),
                        messages,
                        tools: vec![],
                        response_format: Some(llm::classify_format(&variants)),
                        params: Default::default(),
                        stream: false,
                    };
                    let resp = llm::call_model(sh, model, req, cx, None, deadline).await?;
                    let v = llm::parse_json(&resp.message.joined_text()).map_err(|e| {
                        RunError::new(ErrorKind::InvalidOutput, format!("classification is not JSON: {e}"))
                    })?;
                    let class = v.get("class").and_then(Value::as_str).unwrap_or_default().to_string();
                    let conf = v.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
                    (class, conf)
                }
            };
            if !variants.contains(&class) {
                return Err(RunError::new(
                    ErrorKind::InvalidOutput,
                    format!("`{class}` is not a class of {} ({})", k.classes, variants.join(", ")),
                ));
            }
            let value = Value::String(class.clone());
            if let (Some(min), Some(t)) = (k.min_confidence, &k.on_low_confidence)
                && confidence < min
            {
                return Ok(Done { value, writes: vec![], hop: Hop::To(t.clone()) });
            }
            let target = k
                .cases
                .target_for(&class)
                .cloned()
                .ok_or_else(|| RunError::new(ErrorKind::Internal, format!("no case for `{class}`")))?;
            Ok(Done { writes: write_output(step, &value), value, hop: Hop::To(target) })
        }
        StepKind::Match(m) => {
            let v = sh.with_scope(ctx, |s| eval_value(&c, &m.on, s)).map_err(eval_err)?;
            let key = match_key(&v).ok_or_else(|| {
                RunError::new(ErrorKind::Eval, format!("cannot match on {}", agenz_model::json::compact(&v)))
            })?;
            let target = m
                .cases
                .target_for(&key)
                .cloned()
                .ok_or_else(|| RunError::new(ErrorKind::Eval, format!("no case for `{key}`")))?;
            Ok(Done { writes: write_output(step, &v), value: v, hop: Hop::To(target) })
        }
        StepKind::Tool(t) => {
            let input = sh.with_scope(ctx, |s| eval_value(&c, &t.input, s)).map_err(eval_err)?;
            let contract = p.tools.get(&t.tool);
            let input = match contract {
                Some(ct) => p
                    .types
                    .conform(&ct.input, input)
                    .map_err(|e| RunError::new(ErrorKind::Eval, format!("input of `{}`: {e}", t.tool)))?,
                None => input,
            };
            let call_id = format!("{}-{}", step.id, sh.visits_of(step.id.as_str()));
            let res = host_tool(sh, &t.tool, input.clone(), cx).await;
            sh.emitter.emit(Event::ToolCalled {
                step: step.id.clone(),
                branch: cx.branch,
                tool: t.tool.clone(),
                call_id,
                input,
                output: res.as_ref().ok().cloned(),
                error: res.as_ref().err().map(|e| e.message.clone()),
            });
            let value = res?;
            Ok(Done { writes: write_output(step, &value), value, hop: next_hop(step) })
        }
        StepKind::Custom(h) => {
            let view = StateView {
                state: ctx.state.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                input: match &sh.input {
                    Value::Object(o) => o.clone(),
                    _ => Map::new(),
                },
                run_id: Some(sh.run_id),
            };
            let span = tracing::info_span!("agenz.host", agenz.step = %step.id, callback = "handler", handler = %h.handler);
            let patch = {
                use tracing::Instrument;
                sh.inner.host.run_custom(&h.handler, view, cx).instrument(span).await.map_err(RunError::from)?
            };
            for w in &patch.writes {
                if !p.state.contains_key(&w.field) {
                    return Err(RunError::new(
                        ErrorKind::State,
                        format!("handler `{}` wrote unknown state field `{}`", h.handler, w.field),
                    ));
                }
                crate::state::check(&p, ctx.state, w)
                    .map_err(|e| RunError::new(ErrorKind::State, format!("handler `{}`: {}", h.handler, e.message)))?;
            }
            Ok(Done { value: Value::Null, writes: patch.writes, hop: next_hop(step) })
        }
        StepKind::End(e) => {
            let out = sh.with_scope(ctx, |s| -> Result<Map<String, Value>, RunError> {
                let mut m = Map::new();
                for (k, v) in &e.output {
                    m.insert(k.clone(), eval_value(&c, v, s).map_err(eval_err)?);
                }
                Ok(m)
            })?;
            let value = Value::Object(out.clone());
            if e.implicit {
                Ok(Done { value: Value::Null, writes: vec![], hop: Hop::Fallthrough })
            } else {
                Ok(Done { value, writes: vec![], hop: Hop::Finish(out) })
            }
        }
        StepKind::Parallel(_) | StepKind::Map(_) => {
            Err(RunError::new(ErrorKind::Internal, "fork steps are run by the run loop"))
        }
    }
}
