//! `PyChannel`: a channel plugin written in Python, for the people declared with
//! `ask.<name>.<kind>` (`kind` is the plugin's).
//!
//! The facade decides who answers an ask (a person handler wins over the person's
//! channel) and runs `check` once per person of the kind when the agent is built, so the
//! binding hands it one `PyChannel` per registered kind and nothing more.

use std::sync::Arc;

use agenz::HumanChannel;
use agenz::model::{AskRequest, HostError, PersonDecl, SayRequest};
use agenz::ports::{Cx, HumanReply, async_trait};
use pyo3::prelude::*;

use crate::context::CallContext;
use crate::host::{Kind, PyHost, host_error, to_reply};
use crate::invoke::{Args, Callback, call};

pub(crate) struct PyChannel {
    kind: String,
    /// `ask(person, request[, ctx=])`.
    ask: Callback,
    /// `check(person)`, synchronous; raising rejects the person's config.
    check: Option<Arc<Py<PyAny>>>,
    /// `say(person, request[, ctx=])`, if the plugin tells people things.
    say: Option<Callback>,
    /// For the event loop of the run an ask belongs to.
    host: Arc<PyHost>,
}

impl PyChannel {
    pub fn new(
        kind: String,
        ask: Callback,
        check: Option<Arc<Py<PyAny>>>,
        say: Option<Callback>,
        host: Arc<PyHost>,
    ) -> Self {
        PyChannel { kind, ask, check, say, host }
    }
}

/// The message of a raised exception (its type name when it has none).
fn message(py: Python<'_>, e: &PyErr) -> String {
    let text = e.value(py).str().map(|s| s.to_string()).unwrap_or_default();
    if !text.is_empty() {
        return text;
    }
    e.get_type(py).name().map(|n| n.to_string()).unwrap_or_else(|_| "check failed".into())
}

#[async_trait]
impl HumanChannel for PyChannel {
    fn kind(&self) -> &str {
        &self.kind
    }

    /// Runs while the agent is sealed, on the sealing thread (the facade adds where).
    fn check(&self, person: &PersonDecl) -> Result<(), String> {
        let Some(check) = &self.check else { return Ok(()) };
        Python::attach(|py| {
            let p = pythonize::pythonize(py, &person.plugin_view()).map_err(|e| e.to_string())?;
            check.bind(py).call1((p,)).map(|_| ()).map_err(|e| message(py, &e))
        })
    }

    async fn ask(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        let req = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        let args = Args::Many(vec![person.plugin_view(), req]);
        let cb = Callback { func: self.ask.func.clone(), ctx: self.ask.ctx };
        let context = Some(CallContext::new(Kind::Channel, &self.kind, cx));
        call(cb, args, self.host.locals(cx.run_id), context, to_reply)
            .await
            .map_err(|e| host_error(Kind::Channel, &self.kind, e))
    }

    async fn say(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        let Some(say) = &self.say else { return Ok(()) };
        let req = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        let args = Args::Many(vec![person.plugin_view(), req]);
        let cb = Callback { func: say.func.clone(), ctx: say.ctx };
        let context = Some(CallContext::new(Kind::Channel, &self.kind, cx));
        call(cb, args, self.host.locals(cx.run_id), context, ignore)
            .await
            .map_err(|e| host_error(Kind::Channel, &self.kind, e))
    }
}

/// Whatever `say` returns is ignored.
fn ignore(_: &Bound<'_, PyAny>) -> Result<(), String> {
    Ok(())
}
