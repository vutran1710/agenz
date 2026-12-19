//! Ready-made steps (`type: classify`, ...): fixed prompts (`agenz_model::ready`),
//! asks through the step's ordinary ask machinery, and progress kept in the step so
//! a resumed step repeats no model call. One model call is one mock lookup.

use agenz_model::ready::{
    EXTRACT_FIELD_PROMPT, GUARD_KINDS, GUARD_TYPE, MAX_ASKS, TRANSLATE_PROMPT, field_question, length_words,
    system_prompt,
};
use agenz_model::schema::{SchemaMode, schema_for};
use agenz_model::{
    AskId, AskKind, ChatRequest, ErrorKind, EvalError, Length, Message, Meta, Ready, ReadyAction, ReadyKind, RecordTy,
    ResponseFormat, RunError, Ty, ValueExpr,
};
use indexmap::IndexMap;
use serde_json::Map;
use serde_json::{Value, json};

use super::{StepRun, ask_result};
use crate::llm;
use crate::scope::eval_value;
use crate::shared::ReadyProgress;

/// Checks a live reply's text; an `InvalidOutput` error is shown back to the model.
type Check<'a> = Option<&'a (dyn Fn(&str) -> Result<(), RunError> + Send + Sync)>;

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
        // A guard is a safety check: a `from:` naming a value that does not exist is an
        // error, not empty text that would pass as safe.
        let value = match ra.kind {
            Ready::Guard => eval_value(&self.sh.inner.compiled, &ra.from, &self.scope(locals))?,
            _ => self.ready_value(&ra.from, locals)?,
        };
        match &ra.kind {
            Ready::Classify { categories, min_confidence } => {
                let c = Classify { categories, min: *min_confidence };
                self.ready_classify(ra, &c, &text(&value)).await.map(Some)
            }
            Ready::Guard => self.ready_guard(ra, &text(&value)).await.map(Some),
            Ready::Reply { using } => self.ready_reply(ra, using, &text(&value), locals).await.map(Some),
            Ready::Summarize { length } => self.ready_summarize(ra, *length, &text(&value)).await.map(Some),
            Ready::Extract { returns, asks, language } => {
                let e = Extract { returns, asks, language: language.as_deref() };
                self.ready_extract(ra, &e, &text(&value), locals).await
            }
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

    /// The step's saved progress; a rating kept before a pause counts again.
    fn ready_progress(&self) -> ReadyProgress {
        let rp = self.progress().ready.clone().unwrap_or_default();
        if let Some(c) = rp.confidence {
            self.rate_min(c);
        }
        rp
    }

    /// Note one of the model's ratings: for the step's result, and kept in its progress.
    fn rated(&self, rp: &mut ReadyProgress, c: f64) {
        rp.confidence = Some(rp.confidence.map_or(c, |o| o.min(c)));
        self.rate_min(c);
    }

    fn keep(&self, rp: &ReadyProgress) {
        self.progress().ready = Some(rp.clone());
    }

    /// One model call: mocked (one mock lookup per call), or the model with this
    /// system prompt, user message and response format. A live reply that fails `check`
    /// is shown back to the model with what is wrong, up to `llm::REPAIRS` times. With
    /// `rate`, the model rates its answer in the same call (a typed answer comes as
    /// `{answer, confidence}`, free text ends with a `confidence:` line); the rating is
    /// noted and the answer alone is returned.
    #[allow(clippy::too_many_arguments)]
    async fn ready_call(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        system: String,
        user: String,
        response_format: Option<ResponseFormat>,
        stream: bool,
        check: Check<'_>,
        rate: bool,
    ) -> Result<Called, RunError> {
        let call = rp.calls;
        rp.calls += 1;
        if let Some(m) = self.mock()? {
            rp.mocked = true;
            if let Some(d) = m.delay {
                tokio::time::sleep(d).await;
            }
            let v = m.value.clone().map_err(|e| RunError::new(ErrorKind::Gateway, e))?;
            if rate {
                self.rated(rp, m.confidence_at(call));
            }
            return Ok(Called::Mocked(v, m.confidence_at(call)));
        }
        let typed = response_format.is_some();
        let (system, response_format) = if rate {
            (agenz_model::ready::with_rating(&system, typed), response_format.map(llm::rated))
        } else {
            (system, response_format)
        };
        let mut messages = vec![Message::system(system), Message::user(user)];
        let mut repairs = 0;
        loop {
            let req = ChatRequest {
                model: String::new(),
                messages: messages.clone(),
                tools: vec![],
                response_format: response_format.clone(),
                params: Default::default(),
                stream: false,
            };
            let cx = self.cx();
            let left = || self.left();
            let filter = std::sync::Arc::new(std::sync::Mutex::new(crate::rating::TrailerFilter::default()));
            let free_text = rate && !typed;
            let tokens = match stream {
                true if free_text => self.rated_sink(&filter),
                true => self.token_sink(),
                false => None,
            };
            let resp = llm::call_model(&self.sh, &ra.model, req, &cx, tokens, &left).await?;
            let raw = resp.message.joined_text();
            if stream && free_text {
                self.flush_rated(&filter, &raw);
            }
            let rated = match (rate, typed) {
                (false, _) => Ok((raw.clone(), None)),
                (true, false) => {
                    let (t, c) = crate::rating::split_rating(&raw);
                    Ok((t, Some(c.unwrap_or(0.5))))
                }
                (true, true) => crate::rating::unwrap_rated(&raw).map(|(a, c)| {
                    let t = match a {
                        Value::String(s) => s,
                        v => v.to_string(),
                    };
                    (t, Some(c))
                }),
            };
            let checked = rated.and_then(|(t, c)| match check.map(|f| f(&t)) {
                Some(Err(e)) => Err(e),
                _ => Ok((t, c)),
            });
            match checked {
                Err(e) if e.kind == ErrorKind::InvalidOutput && repairs < llm::REPAIRS => {
                    repairs += 1;
                    messages.push(Message::assistant(raw));
                    messages.push(Message::user(llm::repair_prompt(&e.message)));
                }
                Err(e) => return Err(e),
                Ok((text, c)) => {
                    if let Some(c) = c {
                        self.rated(rp, c);
                    }
                    return Ok(Called::Live(text));
                }
            }
        }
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
        let check = |t: &str| -> Result<(), RunError> {
            let class =
                Self::json_reply(t, "the classification")?.get("class").and_then(Value::as_str).map(String::from);
            match class {
                Some(k) if c.categories.contains(&k) => Ok(()),
                Some(k) => Err(invalid(format!("`{k}` is not a category ({})", c.categories.join(", ")))),
                None => Err(invalid("the classification has no `class`")),
            }
        };
        let (class, confidence) = match self
            .ready_call(ra, rp, system, user, Some(classify_format(c.categories)), false, Some(&check), false)
            .await?
        {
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
                    // Outside 0 to 1 (a percent, say) is no rating: unsure.
                    v.get("confidence").and_then(Value::as_f64).filter(|c| (0.0..=1.0).contains(c)).unwrap_or(0.0),
                )
            }
        };
        if !c.categories.contains(&class) {
            return Err(invalid(format!("`{class}` is not a category ({})", c.categories.join(", "))));
        }
        Ok((class, confidence))
    }

    /// The model's category; below `min_confidence`, the last case. It never asks.
    async fn ready_classify(&self, ra: &ReadyAction, c: &Classify<'_>, value: &str) -> Result<Value, RunError> {
        let mut rp = self.ready_progress();
        let (class, confidence) = self.sort(ra, &mut rp, c, value).await?;
        self.keep(&rp);
        self.rate(Meta::with_confidence(confidence));
        let class = if confidence >= c.min { class } else { c.categories.last().cloned().unwrap_or_default() };
        Ok(Value::String(class))
    }

    /// With `language:`, the fixed question and labels in that language, kept in the
    /// step's progress. A step whose model calls are mocked stays in English; a failed
    /// translation too.
    async fn translate(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        lang: &str,
        question: &str,
        labels: Vec<String>,
    ) {
        if rp.mocked {
            return;
        }
        let user = format!("Language: {lang}\n\n{}", json!({ "question": question, "labels": labels }));
        let schema = json!({
            "type": "object",
            "properties": { "question": { "type": "string" }, "labels": { "type": "array", "items": { "type": "string" } } },
            "required": ["question", "labels"],
            "additionalProperties": false
        });
        let got = self.ready_call(
            ra,
            rp,
            TRANSLATE_PROMPT.to_string(),
            user,
            Some(format("translation", schema)),
            false,
            None,
            false,
        );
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
    // extract

    fn record_of(&self, name: &str) -> Result<RecordTy, RunError> {
        self.p()
            .types
            .record(name)
            .cloned()
            .ok_or_else(|| RunError::new(ErrorKind::Internal, format!("`{name}` is not a record type")))
    }

    /// `name: type` for each field, as the model reads them.
    fn field_line(name: &str, ty: &Ty) -> String {
        match ty {
            Ty::Optional(t) => format!("{name}: {t} (optional)"),
            t => format!("{name}: {t}"),
        }
    }

    /// A strict structured-output schema for a record of these fields, each one
    /// nullable (null: not stated), with every type it refers to under the root's `$defs`.
    fn nullable_record<'f>(&self, fields: impl IntoIterator<Item = (&'f String, &'f Ty)>) -> Value {
        let rec = Ty::record(
            fields.into_iter().map(|(f, t)| (f.clone(), Ty::Optional(Box::new(t.strip_optional().clone())))),
        );
        schema_for(&self.p().types, &rec, SchemaMode::Strict)
    }

    /// The model's first reading of the text: every field, null when not stated.
    async fn read_record(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        rec: &RecordTy,
        value: &str,
    ) -> Result<Map<String, Value>, RunError> {
        let fields: Vec<String> = rec.fields.iter().map(|(f, t)| Self::field_line(f, t)).collect();
        let user = format!("Fields:\n{}\n\n{value}", fields.join("\n"));
        let schema = self.nullable_record(&rec.fields);
        let system = system_prompt(ReadyKind::Extract).to_string();
        let json_check = |t: &str| Self::json_reply(t, "the extraction").map(|_| ());
        let v = match self
            .ready_call(ra, rp, system, user, Some(format("extraction", schema)), false, Some(&json_check), true)
            .await?
        {
            Called::Mocked(v, _) => v,
            Called::Live(t) => Self::json_reply(&t, "the extraction")?,
        };
        let Value::Object(mut o) = v else {
            return Err(invalid(format!(
                "the extraction must be a record, found {}",
                agenz_model::json::kind_name(&v)
            )));
        };
        for f in rec.fields.keys() {
            o.entry(f.clone()).or_insert(Value::Null);
        }
        Ok(o)
    }

    /// A person's answer for one field, as the field's value: as given in a mocked test
    /// (JSON read leniently unless the field is text), else read by the model.
    /// `None` when it doesn't fit the field.
    async fn field_answer(
        &self,
        ra: &ReadyAction,
        rp: &mut ReadyProgress,
        field: &str,
        ty: &Ty,
        answer: &str,
    ) -> Result<Option<Value>, RunError> {
        let v = if rp.mocked {
            match ty.strip_optional() {
                Ty::String => Value::String(answer.to_string()),
                _ => llm::parse_json(answer).unwrap_or_else(|_| Value::String(answer.to_string())),
            }
        } else {
            let user = format!("Field: {}\n\n{answer}", Self::field_line(field, ty));
            let value = "value".to_string();
            let schema = self.nullable_record([(&value, ty)]);
            let called = self.ready_call(
                ra,
                rp,
                EXTRACT_FIELD_PROMPT.to_string(),
                user,
                Some(format("field", schema)),
                false,
                None,
                true,
            );
            match called.await? {
                Called::Live(t) => Self::json_reply(&t, "the field's value")?.get("value").cloned().unwrap_or_default(),
                Called::Mocked(v, _) => v,
            }
        };
        if v.is_null() {
            return Ok(None);
        }
        Ok(self.p().types.conform(ty.strip_optional(), v).ok())
    }

    async fn ready_extract(
        &self,
        ra: &ReadyAction,
        e: &Extract<'_>,
        value: &str,
        locals: &IndexMap<String, Value>,
    ) -> Result<Option<Value>, RunError> {
        let rec = self.record_of(e.returns)?;
        let mut rp = self.ready_progress();
        let mut out = match rp.record.clone() {
            Some(Value::Object(o)) => o,
            _ => {
                let o = self.read_record(ra, &mut rp, &rec, value).await?;
                rp.record = Some(Value::Object(o.clone()));
                self.keep(&rp);
                o
            }
        };
        for (field, ty) in &rec.fields {
            if matches!(ty, Ty::Optional(_)) || !out.get(field).is_none_or(Value::is_null) {
                continue;
            }
            let Some(decl) = e.asks.get(field).map(|a| self.decl(a)).transpose()? else {
                return Err(invalid(format!(
                    "the text does not give `{field}`, a required field of {}, and the step asks nobody (`ask:`)",
                    e.returns
                )));
            };
            loop {
                let n = rp.field_asks.get(field).copied().unwrap_or(0);
                if n >= MAX_ASKS {
                    return Err(invalid(format!("no valid `{field}` after {MAX_ASKS} answers")));
                }
                if let Some(lang) = e.language
                    && rp.translated.is_none()
                {
                    self.translate(ra, &mut rp, lang, &field_question(field), vec![]).await;
                }
                let base = format!("{}.{field}", self.step.id);
                let key = if n == 0 { base } else { format!("{base}.{}", n + 1) };
                self.keep(&rp);
                let Some(got) = self.ask(decl, &key, AskKind::Ask, locals).await? else { return Ok(None) };
                let answer = text(&ask_result(decl, got));
                let v = self.field_answer(ra, &mut rp, field, ty, &answer).await?;
                rp.field_asks.insert(field.clone(), n + 1);
                // A translated question is for one field only.
                rp.translated = None;
                if let Some(v) = v {
                    out.insert(field.clone(), v);
                    rp.record = Some(Value::Object(out.clone()));
                    self.keep(&rp);
                    break;
                }
                self.keep(&rp);
            }
        }
        self.p()
            .types
            .conform(&Ty::Named(e.returns.to_string()), Value::Object(out))
            .map(Some)
            .map_err(|err| invalid(format!("the extracted {}: {err}", e.returns)))
    }

    // ---------------------------------------------------------------------------------
    // guard, reply, summarize

    async fn ready_guard(&self, ra: &ReadyAction, value: &str) -> Result<Value, RunError> {
        // Nothing to act on is safe, and no model gets an empty message.
        if value.trim().is_empty() {
            return Ok(json!("safe"));
        }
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
        let check = |t: &str| -> Result<(), RunError> {
            let v = Self::json_reply(t, "the guard's verdict")?;
            match v.get("verdict").and_then(Value::as_str).map(str::to_lowercase).as_deref() {
                Some("safe" | "unsafe") => Ok(()),
                _ => Err(invalid(format!("the guard's verdict is not `safe` or `unsafe`: {t}"))),
            }
        };
        let v = match self
            .ready_call(
                ra,
                &mut rp,
                system,
                value.to_string(),
                Some(format("guard", schema)),
                false,
                Some(&check),
                true,
            )
            .await?
        {
            Called::Mocked(v, _) => v,
            Called::Live(t) => {
                // Only a verdict of `safe` lets the message through; anything unreadable
                // fails the step.
                let v = Self::json_reply(&t, "the guard's verdict")?;
                let verdict = v.get("verdict").and_then(Value::as_str).map(str::to_lowercase);
                match verdict.as_deref() {
                    Some("safe") => json!("safe"),
                    Some("unsafe") => json!({ "unsafe": { "kind": v.get("kind").cloned().unwrap_or(Value::Null) } }),
                    _ => return Err(invalid(format!("the guard's verdict is not `safe` or `unsafe`: {t}"))),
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
        // The facts come first, and the message as one JSON string, so the message
        // cannot pose as facts.
        let quoted = serde_json::to_string(message).unwrap_or_default();
        let user = format!("Facts:\n{facts}\n\nMessage, as a JSON string:\n{quoted}");
        let system = system_prompt(ReadyKind::Reply).to_string();
        let mut rp = self.ready_progress();
        self.text_reply(self.ready_call(ra, &mut rp, system, user, None, true, None, true).await?)
    }

    async fn ready_summarize(&self, ra: &ReadyAction, length: Length, value: &str) -> Result<Value, RunError> {
        if value.trim().is_empty() {
            return Ok(json!(""));
        }
        let system = system_prompt(ReadyKind::Summarize).replace("{length}", length_words(length));
        let mut rp = self.ready_progress();
        self.text_reply(self.ready_call(ra, &mut rp, system, value.to_string(), None, false, None, true).await?)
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

/// An extract step's settings, borrowed from its action.
struct Extract<'a> {
    returns: &'a str,
    asks: &'a IndexMap<String, AskId>,
    language: Option<&'a str>,
}

/// A classify step's settings, borrowed from its action.
struct Classify<'a> {
    categories: &'a [String],
    min: f64,
}
