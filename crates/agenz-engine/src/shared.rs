//! What the run's driver shares with the steps it runs.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agenz_model::{AskRequest, Event, EventEnvelope, Message, RunError, RunId, Usage, Value};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::clock::RunClock;
use crate::{EventSink, Inner};

pub(crate) struct Emitter {
    sink: Option<EventSink>,
    seq: AtomicU64,
    run_id: RunId,
}

impl Emitter {
    pub fn new(sink: Option<EventSink>, run_id: RunId) -> Self {
        Emitter { sink, seq: AtomicU64::new(0), run_id }
    }
    pub fn emit(&self, event: Event) {
        if let Some(s) = &self.sink {
            let seq = self.seq.fetch_add(1, Ordering::SeqCst);
            s(EventEnvelope { v: agenz_model::event::EVENT_SCHEMA_VERSION, seq, run_id: self.run_id, event });
        }
    }
    pub fn wants_tokens(&self) -> bool {
        self.sink.is_some()
    }
}

/// A request from a step to the driver.
pub(crate) enum DriverMsg {
    /// Save a checkpoint before `delivering` goes to a person (`07-execution.md`,
    /// "Asks"), with the step's progress and asks so far.
    SaveBeforeAsk {
        ticket: u64,
        thread: u32,
        progress: Progress,
        log: AskLog,
        delivering: AskRequest,
        reply: oneshot::Sender<Result<(), RunError>>,
    },
}

/// Run-wide data shared with every step in flight.
pub(crate) struct Shared {
    pub inner: Arc<Inner>,
    pub run_id: RunId,
    /// `$input`, as a JSON string.
    pub input: Value,
    /// `$context`, as a JSON object.
    pub context: Value,
    pub emitter: Emitter,
    /// The run's cancellation token; every step's token is a child of it.
    pub cancel: CancellationToken,
    pub clock: RunClock,
    pub usage: Mutex<Usage>,
    pub to_driver: mpsc::UnboundedSender<DriverMsg>,
}

impl Shared {
    pub fn now_ms(&self) -> u64 {
        self.inner.opts.clock.now_ms()
    }
    pub fn add_usage(&self, u: &Usage) {
        self.usage.lock().expect("usage").add(u);
    }
}

/// What a step did with asks while it ran: answers it got (or defaults on expiry),
/// deadlines it started, requests still waiting for a person, and every key it used.
#[derive(Clone, Debug, Default)]
pub(crate) struct AskLog {
    pub answers: IndexMap<String, Value>,
    pub deadlines: IndexMap<String, u64>,
    pub waiting: Vec<AskRequest>,
    pub used: Vec<String>,
}

impl AskLog {
    pub fn use_key(&mut self, key: &str) {
        if !self.used.iter().any(|k| k == key) {
            self.used.push(key.to_string());
        }
    }
    pub fn wait(&mut self, req: AskRequest) {
        if !self.waiting.iter().any(|r| r.key == req.key) {
            self.waiting.push(req);
        }
    }
}

/// `Thread::progress`: work done inside the current step. Present from the moment the
/// step is counted until it ends, so a resumed step is not counted (or forked) twice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Progress {
    /// The step run's number (`steps_executed` after counting it): the `group` of the
    /// branches it forks.
    pub seq: u32,
    /// Fields that read as null for this step: written only by branches that `wait:
    /// first` (or a list) went ahead without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masked: Vec<String>,
    /// Ask keys this step is waiting on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<String>,
    /// Keys of the `say:` messages this step run has delivered, so a step resumed
    /// after a pause does not send them again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub said: Vec<String>,
    /// A prompt step's conversation, kept across confirmations that paused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptProgress>,
    /// A ready-made step's work so far, kept across the asks that paused it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<ReadyProgress>,
    /// The highest the step's own rating may be, kept across a pause: 0 once an ask's
    /// default answered for someone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<f64>,
}

/// What a ready-made step learned before it paused, so a resumed step repeats no
/// model call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ReadyProgress {
    /// Model calls made (the next call's index, for mocks).
    pub calls: u32,
    /// Extract: the record filled so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Value>,
    /// Extract: questions asked so far, per field.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub field_asks: IndexMap<String, u32>,
    /// The step's model call was mocked: an `extract` field answer is then the field's
    /// value as given (the model never runs in a mocked test).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mocked: bool,
    /// With `language:`: `{"question", "labels"}` in that language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translated: Option<Value>,
    /// The lowest rating the model gave its answers so far (kept across a pause).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

impl Progress {
    pub fn from_value(v: Option<&Value>) -> Option<Progress> {
        v.and_then(|v| serde_json::from_value(v.clone()).ok())
    }
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct PromptProgress {
    pub messages: Vec<Message>,
    /// Model rounds that asked for tools.
    pub rounds: u32,
    /// Confirmations asked so far (`<step>.confirm.<n>`).
    pub confirms: u32,
    /// Ask tool calls so far (`<step>.ask.<n>`).
    #[serde(default)]
    pub asks: u32,
    /// Say tool calls so far.
    #[serde(default)]
    pub says: u32,
    /// The tool calls of the round in progress.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<CallProgress>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct CallProgress {
    pub id: String,
    pub name: String,
    pub args: Value,
    /// The confirmation's (or the ask tool's) ask key, once numbered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// The result given back to the model, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default)]
    pub is_error: bool,
}
