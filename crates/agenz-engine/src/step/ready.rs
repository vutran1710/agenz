//! Ready-made steps (`type: classify`, ...): fixed prompts (`agenz_model::ready`),
//! asks through the step's ordinary ask machinery, and progress kept in the step so
//! a resumed step repeats no model call. One model call is one mock lookup.

use agenz_model::ready::{
    CLASSIFY_QUESTION, GUARD_KINDS, GUARD_TYPE, MAX_ASKS, TRANSLATE_PROMPT, length_words, system_prompt, words,
};
use agenz_model::{
    AskDecl, AskKind, ChatRequest, ErrorKind, EvalError, Length, Message, Ready, ReadyAction, ReadyKind,
    ResponseFormat, RunError, Ty, ValueExpr,
};
use indexmap::IndexMap;
use serde_json::{Value, json};

use super::{StepRun, ask_result};
use crate::llm;
use crate::scope::eval_value;
use crate::shared::ReadyProgress;

/// What one model call gave: the mock's value with its confidence, or the model's text.
enum Called {
    Mocked(Value, f64),
    Live(String),
}

/// A value as the text the model reads: text as is, nothing as empty, the rest as JSON.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => agenz_model::json::compact(other),
    }
}

fn format(name: &str, schema: Value) -> ResponseFormat {
    ResponseFormat { name: name.into(), schema }
}

fn classify_format(names: &[String]) -> ResponseFormat {
    format(
        "classification",
        json!({
            "type": "object",
            "properties": { "class": { "type": "string", "enum": names }, "confidence": { "type": "number" } },
            "required": ["class", "confidence"],
            "additionalProperties": false
        }),
    )
}

fn invalid(m: impl Into<String>) -> RunError {
    RunError::new(ErrorKind::InvalidOutput, m)
}

impl StepRun {
    /// A ready-made step. `None` while a person's answer is awaited.
    pub(super) async fn ready(
        &self,
        ra: &ReadyAction,
        locals: &IndexMap<String, Value>,
    ) -> Result<Option<Value>, RunError> {
        let value = self.ready_value(&ra.from, locals)?;
        match &ra.kind {
            Ready::Classify { categories, min_confidence, ask, language } => {
                let decl = ask.as_ref().map(|a| self.decl(a)).transpose()?;
                let c = Classify { categories, min: *min_confidence, decl, language: language.as_deref() };
                self.ready_classify(ra, &c, &text(&value), locals).await
            }
            Ready::Guard => self.ready_guard(ra, &text(&value)).await.map(Some),
            Ready::Reply { using } => self.ready_reply(ra, using, &text(&value), locals).await.map(Some),
            Ready::Summarize { length } => self.ready_summarize(ra, *length, &text(&value)).await.map(Some),
            Ready::Extract { .. } => Err(RunError::new(ErrorKind::Internal, "extract steps run from Task 6 on")),
        }
    }

    /// A `from:` or `using:` value; a missing one reads as nothing.
    fn ready_value(&self, v: &ValueExpr, locals: &IndexMap<String, Value>) -> Result<Value, RunError> {
        match eval_value(&self.sh.inner.compiled, v, &self.scope(locals)) {
            Ok(v) => Ok(v),
            Err(EvalError::Missing(_)) => Ok(Value::Null),
            Err(e) => Err(RunError::from(e)),
        }
    }

    fn ready_progress(&self) -> ReadyProgress {
        self.progress().ready.clone().unwrap_or_default()
    }

    fn keep(&self, rp: &ReadyProgress) {
        self.progress().ready = Some(rp.clone());
    }

    /// One model call: mocked (one mock lookup per call), or the model with this
    /// system prompt, user message and response format.
    async fn ready_call(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        system: String,
        user: String,
        response_format: Option<ResponseFormat>,
        stream: bool,
    ) -> Result<Called, RunError> {
        let call = rp.calls;
        rp.calls += 1;
        if let Some(m) = self.mock()? {
            if let Some(d) = m.delay {
                tokio::time::sleep(d).await;
            }
            let v = m.value.clone().map_err(|e| RunError::new(ErrorKind::Gateway, e))?;
            return Ok(Called::Mocked(v, m.confidence_at(call)));
        }
        let req = ChatRequest {
            model: String::new(),
            messages: vec![Message::system(system), Message::user(user)],
            tools: vec![],
            response_format,
            params: Default::default(),
            stream: false,
        };
        let cx = self.cx();
        let left = || self.left();
        let tokens = if stream { self.token_sink() } else { None };
        let resp = llm::call_model(&self.sh, &ra.model, req, &cx, tokens, &left).await?;
        Ok(Called::Live(resp.message.joined_text()))
    }

    /// A live JSON reply, parsed.
    fn json_reply(text: &str, what: &str) -> Result<Value, RunError> {
        llm::parse_json(text).map_err(|e| invalid(format!("{what} is not JSON: {e}")))
    }

    // ---------------------------------------------------------------------------------
    // classify

    /// Sort `value` into one category: `(category, confidence)`.
    async fn sort(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        c: &Classify<'_>,
        value: &str,
    ) -> Result<(String, f64), RunError> {
        let user = format!("Categories: {}\n\n{value}", c.categories.join(", "));
        let system = system_prompt(ReadyKind::Classify).to_string();
        let (class, confidence) =
            match self.ready_call(ra, rp, system, user, Some(classify_format(c.categories)), false).await? {
                Called::Mocked(Value::String(s), conf) => (s, conf),
                Called::Mocked(Value::Object(o), conf) => (
                    o.get("class").and_then(Value::as_str).unwrap_or_default().to_string(),
                    o.get("confidence").and_then(Value::as_f64).unwrap_or(conf),
                ),
                Called::Mocked(other, _) => {
                    return Err(invalid(format!(
                        "a mocked category must be text, found {}",
                        agenz_model::json::compact(&other)
                    )));
                }
                Called::Live(t) => {
                    let v = Self::json_reply(&t, "the classification")?;
                    (
                        v.get("class").and_then(Value::as_str).unwrap_or_default().to_string(),
                        v.get("confidence").and_then(Value::as_f64).unwrap_or(0.0),
                    )
                }
            };
        if !c.categories.contains(&class) {
            return Err(invalid(format!("`{class}` is not a category ({})", c.categories.join(", "))));
        }
        Ok((class, confidence))
    }

    async fn ready_classify(
        &self,
        ra: &ReadyAction,
        c: &Classify<'_>,
        value: &str,
        locals: &IndexMap<String, Value>,
    ) -> Result<Option<Value>, RunError> {
        let last = || Ok(Some(Value::String(c.categories.last().cloned().unwrap_or_default())));
        let mut rp = self.ready_progress();
        if rp.calls == 0 {
            let (class, confidence) = self.sort(ra, &mut rp, c, value).await?;
            self.keep(&rp);
            if confidence >= c.min {
                return Ok(Some(Value::String(class)));
            }
        }
        let Some(decl) = c.decl else { return last() };
        while rp.asks < MAX_ASKS {
            if let Some(lang) = c.language
                && rp.translated.is_none()
            {
                let labels = c.categories.iter().map(|n| words(n)).collect();
                self.translate(ra, &mut rp, lang, CLASSIFY_QUESTION, labels).await;
            }
            let key = if rp.asks == 0 { self.step.id.to_string() } else { format!("{}.{}", self.step.id, rp.asks + 1) };
            self.keep(&rp);
            let Some(got) = self.ask(decl, &key, AskKind::Ask, locals).await? else { return Ok(None) };
            match ask_result(decl, got) {
                Value::String(pick) if c.categories.contains(&pick) => return Ok(Some(Value::String(pick))),
                Value::Object(o) => {
                    let own = o.get(agenz_model::ask::OTHER).and_then(Value::as_str).unwrap_or_default().to_string();
                    let (class, confidence) = self.sort(ra, &mut rp, c, &own).await?;
                    rp.asks += 1;
                    self.keep(&rp);
                    if confidence >= c.min {
                        return Ok(Some(Value::String(class)));
                    }
                }
                other => {
                    return Err(RunError::new(
                        ErrorKind::InvalidAnswer,
                        format!("answer to `{key}`: {} is not a category", agenz_model::json::compact(&other)),
                    ));
                }
            }
        }
        last()
    }

    /// With `language:`, the fixed question and labels in that language, kept in the
    /// step's progress. Mocked runs stay in English; a failed translation too.
    async fn translate(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        lang: &str,
        question: &str,
        labels: Vec<String>,
    ) {
        if self.sh.inner.opts.mocks.is_some() {
            return;
        }
        let user = format!("Language: {lang}\n\n{}", json!({ "question": question, "labels": labels }));
        let schema = json!({
            "type": "object",
            "properties": { "question": { "type": "string" }, "labels": { "type": "array", "items": { "type": "string" } } },
            "required": ["question", "labels"],
            "additionalProperties": false
        });
        let got =
            self.ready_call(ra, rp, TRANSLATE_PROMPT.to_string(), user, Some(format("translation", schema)), false);
        match got.await {
            Ok(Called::Live(t)) => match llm::parse_json(&t) {
                Ok(v) => rp.translated = Some(v),
                Err(e) => tracing::warn!(error = %e, "the translation is not JSON; asking in English"),
            },
            Ok(Called::Mocked(..)) => {}
            Err(e) => tracing::warn!(error = %e.message, "translating the question failed; asking in English"),
        }
    }

    // ---------------------------------------------------------------------------------
    // guard, reply, summarize

    async fn ready_guard(&self, ra: &ReadyAction, value: &str) -> Result<Value, RunError> {
        let mut rp = self.ready_progress();
        let schema = json!({
            "type": "object",
            "properties": {
                "verdict": { "type": "string", "enum": ["safe", "unsafe"] },
                "kind": { "anyOf": [{ "type": "string", "enum": GUARD_KINDS }, { "type": "null" }] }
            },
            "required": ["verdict", "kind"],
            "additionalProperties": false
        });
        let system = system_prompt(ReadyKind::Guard).to_string();
        let v = match self
            .ready_call(ra, &mut rp, system, value.to_string(), Some(format("guard", schema)), false)
            .await?
        {
            Called::Mocked(v, _) => v,
            Called::Live(t) => {
                let v = Self::json_reply(&t, "the guard's verdict")?;
                match v.get("verdict").and_then(Value::as_str) {
                    Some("unsafe") => json!({ "unsafe": { "kind": v.get("kind").cloned().unwrap_or(Value::Null) } }),
                    _ => json!("safe"),
                }
            }
        };
        self.p()
            .types
            .conform(&Ty::Named(GUARD_TYPE.into()), v)
            .map_err(|e| invalid(format!("the guard's verdict: {e}")))
    }

    async fn ready_reply(
        &self,
        ra: &ReadyAction,
        using: &[ValueExpr],
        message: &str,
        locals: &IndexMap<String, Value>,
    ) -> Result<Value, RunError> {
        let mut facts = vec![];
        for u in using {
            facts.push(agenz_model::json::compact(&self.ready_value(u, locals)?));
        }
        let facts = if facts.is_empty() { "(none)".to_string() } else { facts.join("\n") };
        let user = format!("Message:\n{message}\n\nFacts:\n{facts}");
        let system = system_prompt(ReadyKind::Reply).to_string();
        let mut rp = self.ready_progress();
        self.text_reply(self.ready_call(ra, &mut rp, system, user, None, true).await?)
    }

    async fn ready_summarize(&self, ra: &ReadyAction, length: Length, value: &str) -> Result<Value, RunError> {
        let system = system_prompt(ReadyKind::Summarize).replace("{length}", length_words(length));
        let mut rp = self.ready_progress();
        self.text_reply(self.ready_call(ra, &mut rp, system, value.to_string(), None, false).await?)
    }

    fn text_reply(&self, called: Called) -> Result<Value, RunError> {
        match called {
            Called::Live(t) => Ok(Value::String(t)),
            Called::Mocked(Value::String(s), _) => Ok(Value::String(s)),
            Called::Mocked(other, _) => {
                Err(invalid(format!("mocked answer: expected text, found {}", agenz_model::json::kind_name(&other))))
            }
        }
    }
}

/// A classify step's settings, borrowed from its action.
struct Classify<'a> {
    categories: &'a [String],
    min: f64,
    decl: Option<&'a AskDecl>,
    language: Option<&'a str>,
}
