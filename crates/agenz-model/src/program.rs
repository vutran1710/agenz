//! The validated, compiled form of an agent file.
//!
//! An agent file is a flat graph of named steps (spec "Steps" and "Flow"). The loader
//! resolves everything the engine needs ahead of time: each step's action and result
//! type, its default `next` (the step written after it), every parallel group with the
//! step where its branches meet, every ask, and the type and reducer of every state
//! field. The engine never re-reads YAML.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::diag::Span;
use crate::duration::Dur;
use crate::ids::{AskId, Digest, StepId};
use crate::reducer::FieldType;
use crate::types::{Ty, TypeTable};

/// Index of a compiled expression in the expression table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExprId(pub u32);

/// Index of a compiled template in the template table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TemplateId(pub u32);

/// The implicit person when an agent has no `ask:` block.
pub const USER: &str = "user";

/// A program: everything the engine needs, as plain data. Compiled expressions live
/// beside it in `agenz_expr::Compiled`, indexed by [`ExprId`] / [`TemplateId`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub digest: Digest,
    /// `types:` (every record and choice shape, by name), plus the synthetic type the
    /// loader makes for each classify step's categories (`<step>.categories`).
    pub types: TypeTable,
    /// Every state field: step results under their `save` name, and `state:` entries.
    /// Undeclared fields keep the latest value written.
    pub state: IndexMap<String, FieldType>,
    pub gateways: IndexMap<String, GatewayDecl>,
    /// Named models. `model: x` gives one model named [`DEFAULT_MODEL`]. Steps without
    /// `model:` use the first.
    pub models: IndexMap<String, ModelDecl>,
    pub limits: Limits,
    pub checkpoints: Option<CheckpointConfig>,
    /// Everyone the agent may ask (`ask:` block). Without one: the implicit [`USER`].
    pub people: IndexMap<String, PersonDecl>,
    pub tools: IndexMap<String, ToolDecl>,
    /// `run:` handler names, in order of first use.
    pub handlers: Vec<String>,
    /// Steps in the order written. The first is where a run starts.
    pub steps: IndexMap<StepId, Step>,
    /// Every ask: `ask:` steps, inline `ask.<person>(...)` calls and tool confirmations.
    pub asks: IndexMap<AskId, AskDecl>,
    pub trace_content: bool,
    pub requirements: Requirements,
}

/// The name `model: x` gives its one model.
pub const DEFAULT_MODEL: &str = "default";

impl Program {
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.get(id)
    }

    /// Where every run starts: the first step written.
    pub fn first_step(&self) -> &StepId {
        self.steps.keys().next().expect("a program has at least one step")
    }

    /// The model a step uses when it names none.
    pub fn default_model(&self) -> Option<&str> {
        self.models.keys().next().map(String::as_str)
    }

    /// Compute the digest: SHA-256 over the canonical JSON of the program with spans
    /// and the digest field excluded. Prompt file text is inside the compiled
    /// templates, so editing a prompt file changes the digest.
    pub fn compute_digest(&self) -> Digest {
        let mut copy = self.clone();
        copy.digest = Digest::default();
        // Where runs are stored does not change what a checkpoint means.
        copy.checkpoints = None;
        let v = serde_json::to_value(&copy).unwrap_or(Value::Null);
        let text = crate::json::canonical_string(&v);
        let mut h = Sha256::new();
        h.update(text.as_bytes());
        let out = h.finalize();
        let mut hex = String::with_capacity(71);
        hex.push_str("sha256:");
        for b in out {
            hex.push_str(&format!("{b:02x}"));
        }
        Digest(hex)
    }

    /// Whether a run can pause: some ask can wait for a person.
    pub fn can_pause(&self) -> bool {
        !self.asks.is_empty()
    }
}

/// Names the host must provide, collected from the file.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Requirements {
    /// Tools declared `{}` (provided by the app), in file order.
    pub tools: Vec<String>,
    /// `run:` handlers.
    pub handlers: Vec<String>,
    /// People declared `{}` (the app delivers their questions).
    pub people: Vec<String>,
    /// Gateways of `type: custom`.
    pub adapters: Vec<String>,
}

// ---------------------------------------------------------------------------------
// Steps

/// One named step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub id: StepId,
    pub action: Action,
    /// The field the step's result is saved under: `save:`, default the step name.
    /// `None` for steps without a result (routing steps, `return`). Steps are the only
    /// thing that changes state.
    pub save: Option<String>,
    pub next: Next,
    /// `match:`: what the `next:` cases are matched against. `None`: the step's own
    /// result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_on: Option<MatchOn>,
    /// `wait:` for results of parallel branches still running.
    pub wait: Wait,
    /// `check:`: validated before the step runs, in the order written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    /// The step's own `timeout`; `None`: `limits.step_timeout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
    pub on_error: OnError,
    /// `say_before:`: told once the step has its input, before its action runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub say_before: Vec<SayHook>,
    /// `say:`: told after the step succeeds, before it routes; may read its result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub say: Vec<SayHook>,
    /// `on_error: { to: <step>, say: … }`: told as the run takes that edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_error_say: Vec<SayHook>,
    /// The step's own `max_runs:`; `None`: `limits.max_runs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
    /// `on_max:` as written: where the run goes instead of running the step past its
    /// `max_runs` (a step, or `end`); `None`: not written, the end of the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_max: Option<Target>,
    /// `on_max: { to: …, say: … }`: told as the run takes that edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_max_say: Vec<SayHook>,
    /// A prompt step's `on_max_tool_rounds:`: where the run goes when the model asks
    /// for tool calls past `max_tool_rounds` (a step, or `end`), the target receiving
    /// the step's work so far. `None`: not written, the step fails at the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_max_tool_rounds: Option<Target>,
    /// `on_max_tool_rounds: { to: …, say: … }`: told as the run takes that edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_max_tool_rounds_say: Vec<SayHook>,
    /// State fields this step reads anywhere (action, `with`, prompts, `match`,
    /// `check`), for waiting on parallel branches. Computed by the loader.
    pub reads: Vec<String>,
    /// `meta:`: how the result's confidence combines, and fields added to its `_meta`.
    #[serde(default, skip_serializing_if = "crate::meta::MetaSpec::is_default")]
    pub meta: crate::meta::MetaSpec,
    /// The roots whose confidence counts toward the result's (`input`, `run.input`,
    /// `context` or a field): what the prompt, `system`, `with:`, `from:` or action reads,
    /// plus `input` when the step works on it by default. Computed by the loader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rated_reads: Vec<String>,
    /// The static type of this step's result.
    pub result_ty: Ty,
    #[serde(skip, default)]
    pub span: Span,
}

impl Step {
    /// The step `on_max` goes to; `None` for the end of the run (written or not).
    pub fn on_max_step(&self) -> Option<&StepId> {
        match &self.on_max {
            Some(Target::Step { step }) => Some(step),
            _ => None,
        }
    }

    /// The step `on_max_tool_rounds` goes to; `None` for the end, or not written.
    pub fn on_max_tool_rounds_step(&self) -> Option<&StepId> {
        match &self.on_max_tool_rounds {
            Some(Target::Step { step }) => Some(step),
            _ => None,
        }
    }
}

impl Step {
    /// The kind word shown in graphs and traces.
    pub fn kind_name(&self) -> &'static str {
        self.action.kind_name()
    }
}

/// What a step does: at most one action per step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// `prompt:`, or no action with the text found in `prompts:` by the step name.
    Prompt(PromptAction),
    Tool(ToolAction),
    /// `type: <kind>`: a ready-made step whose prompt is fixed inside Agenz.
    Ready(ReadyAction),
    Ask(AskAction),
    Run(RunAction),
    /// `return:`: ends the run with this value as its output.
    Return {
        value: ValueExpr,
    },
    /// No action: a `match:` that only decides where to go, or only hooks (`say:`).
    /// Passes its input on.
    Route,
}

impl Action {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Action::Prompt(_) => "prompt",
            Action::Tool(_) => "tool",
            Action::Ready(r) => r.kind.kind().as_str(),
            Action::Ask(_) => "ask",
            Action::Run(_) => "run",
            Action::Return { .. } => "return",
            Action::Route => "route",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PromptAction {
    pub prompt: TemplateRef,
    /// The step's `system:` (inline or `prompts/<step>.system.md`), else
    /// `prompts/_system.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<TemplateRef>,
    /// The model's name in `Program::models`.
    pub model: String,
    /// Tools the model may call itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// `tools: [ask.<person>]` / `[ask]`: the model may ask a person (`<step>.ask`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<PersonTool>,
    /// `tools: [say.<person>]` / `[say]`: the model may tell a person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub says: Vec<PersonTool>,
    pub max_tool_rounds: u32,
    /// `returns:`; `None`: plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<Ty>,
}

/// `ask.<person>` / `say.<person>` in a prompt step's `tools:` (`who` is the person), or
/// bare `ask` / `say` (`who: None`: the model names a declared person).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonTool {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
}

impl PersonTool {
    /// The tool's name for the model: `ask_customer`, or `ask`.
    pub fn name(&self, verb: &str) -> String {
        match &self.who {
            Some(p) => format!("{verb}_{p}"),
            None => verb.to_string(),
        }
    }
}

/// The ask a prompt step's ask tool uses: `<step>.ask`.
pub fn ask_tool_id(step: &str) -> AskId {
    AskId::new(format!("{step}.ask"))
}

/// Default `max_tool_rounds` of a prompt step.
pub const DEFAULT_MAX_TOOL_ROUNDS: u32 = 8;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolAction {
    pub tool: String,
    /// `with:`; `None`: the tool gets `{}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with: Option<ValueExpr>,
}

/// A ready-made step (`type: classify`, ...): data and settings only, no prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadyAction {
    pub kind: Ready,
    /// `from:` (default `$input`); `reply` reads `$input`.
    pub from: ValueExpr,
    pub model: String,
}

/// The kind of a ready-made step, with its settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Ready {
    /// The categories are the `next:` case names, in order. Below `min_confidence` the
    /// result is the last category: classify never asks.
    Classify {
        categories: Vec<String>,
        min_confidence: f64,
    },
    /// `returns`: a record type's name; `asks`: each required top-level field's ask
    /// (empty without `ask:`).
    Extract {
        returns: String,
        #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
        asks: IndexMap<String, AskId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    Guard,
    Reply {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        using: Vec<ValueExpr>,
    },
    Summarize {
        #[serde(default)]
        length: Length,
    },
}

impl Ready {
    pub fn kind(&self) -> ReadyKind {
        match self {
            Ready::Classify { .. } => ReadyKind::Classify,
            Ready::Extract { .. } => ReadyKind::Extract,
            Ready::Guard => ReadyKind::Guard,
            Ready::Reply { .. } => ReadyKind::Reply,
            Ready::Summarize { .. } => ReadyKind::Summarize,
        }
    }
}

/// The ready-made step types, by the name written after `type:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadyKind {
    Classify,
    Extract,
    Guard,
    Reply,
    Summarize,
}

impl ReadyKind {
    pub const ALL: [ReadyKind; 5] =
        [ReadyKind::Classify, ReadyKind::Extract, ReadyKind::Guard, ReadyKind::Reply, ReadyKind::Summarize];

    pub fn as_str(self) -> &'static str {
        match self {
            ReadyKind::Classify => "classify",
            ReadyKind::Extract => "extract",
            ReadyKind::Guard => "guard",
            ReadyKind::Reply => "reply",
            ReadyKind::Summarize => "summarize",
        }
    }

    pub fn parse(s: &str) -> Option<ReadyKind> {
        ReadyKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// `summarize`'s `length:`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Length {
    #[default]
    Short,
    Medium,
    Long,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskAction {
    /// The ask's declaration in `Program::asks` (its id is the step name).
    pub ask: AskId,
}

/// One message of a `say:` hook: `{ person: message }`. Telling does not wait.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SayHook {
    /// Who is told: a name from the agent's `ask:` block, or `user`.
    pub to: String,
    pub message: TemplateRef,
    /// `{ person: { message: …, metadata: … } }`: structured data sent with the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ValueExpr>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunAction {
    pub handler: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with: Option<ValueExpr>,
}

/// `match:`: one value, or a list matched by `"a, b"` patterns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "m", content = "of", rename_all = "snake_case")]
pub enum MatchOn {
    One(ValueExpr),
    Tuple(Vec<ValueExpr>),
}

/// `wait:`, for results of parallel branches that are still running.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "w", content = "steps", rename_all = "snake_case")]
pub enum Wait {
    /// Until every result the step reads exists.
    #[default]
    All,
    /// Until any one of them exists; the others read as empty.
    First,
    /// Until the results of these steps exist.
    Steps(Vec<StepId>),
}

/// `on_error:` of a step.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "do", content = "step", rename_all = "snake_case")]
pub enum OnError {
    #[default]
    Fail,
    /// Continue to `next` with an empty (`null`) result.
    Skip,
    Goto(StepId),
}

/// One `check:` entry: `$invoice.amount: number > 0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    /// The value checked (`$invoice.amount`).
    pub value: ExprRef,
    /// The type it must have (`number`).
    pub ty: Ty,
    /// The rest of the rule (`> 0`), compiled with the value bound as `$_`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cond: Option<ExprRef>,
    /// The rule as written (`number > 0`), for the error message.
    pub rule: String,
}

// ---------------------------------------------------------------------------------
// Flow

/// Where the run goes after a step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "n", rename_all = "snake_case")]
pub enum Next {
    /// No `next:`: the step written after this one, or the end of the run after the
    /// last step.
    Default { to: Option<StepId> },
    /// `next: x`, `next: end` or `next: [a, b]`.
    To { target: Target },
    /// `next:` with cases, matched against `match:` (or the step's result).
    Cases { cases: Vec<Case> },
}

/// A place the run goes to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum Target {
    Step {
        step: StepId,
    },
    /// End the run; the output is the result of the last step that ran.
    End,
    /// Run each branch in parallel, from its first step until it reaches `join`, the
    /// first step every branch reaches. `join` runs once, when its `wait:` is met.
    /// `may_write[i]`: the state fields branch `i` may write before the join.
    /// `with[i]`: what branch `i` receives (`split:`); empty for `next: [a, b]`, where
    /// every branch receives what the step passed on.
    Parallel {
        branches: Vec<StepId>,
        join: StepId,
        may_write: Vec<Vec<String>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        with: Vec<SplitInput>,
    },
}

/// What one `split:` branch receives: a value read after the step's action. A null
/// value skips the branch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitInput {
    pub value: ValueExpr,
    /// The `$` roots the value reads, for its `_meta`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<String>,
}

impl Target {
    pub fn step(id: impl Into<StepId>) -> Self {
        Target::Step { step: id.into() }
    }
}

/// One `next:` case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Case {
    pub pattern: Pattern,
    /// The case key as written (`"no, _"`), for graphs and messages.
    pub label: String,
    pub target: Target,
    /// A classify category's `description` (`{ to: step, description: ... }`), shown to
    /// the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `{ to: …, say: … }`: told when the run takes this case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub say: Vec<SayHook>,
}

/// A `next:` case pattern, resolved against the matched value's type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "p", content = "v", rename_all = "snake_case")]
pub enum Pattern {
    /// `_`: anything.
    Any,
    /// A choice of a `one of` value or a classify category: the string itself, or an
    /// object whose one key is the choice.
    Choice(String),
    /// `other`: a free-text answer (`{ "other": "..." }`) of an ask with `allow_other`.
    Other,
    /// An exact value: `yes`/`no` on a yes/no value, `"gold"`, `3`.
    Value(Value),
    /// `"a, b"` against a list `match:`.
    Tuple(Vec<Pattern>),
}

// ---------------------------------------------------------------------------------
// Values

/// A value position: literal JSON, an expression, a template, or a structure of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "v", rename_all = "snake_case")]
pub enum ValueExpr {
    Literal { value: Value },
    Expr(ExprRef),
    Template(TemplateRef),
    Object { fields: IndexMap<String, ValueExpr> },
    Array { items: Vec<ValueExpr> },
}

impl ValueExpr {
    /// The value as written: an expression's or template's text, a literal as JSON.
    pub fn src(&self) -> String {
        match self {
            ValueExpr::Literal { value } => value.to_string(),
            ValueExpr::Expr(e) => e.src.clone(),
            ValueExpr::Template(t) => t.src.clone(),
            ValueExpr::Object { fields } => {
                let f: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {}", v.src())).collect();
                format!("{{ {} }}", f.join(", "))
            }
            ValueExpr::Array { items } => {
                format!("[{}]", items.iter().map(ValueExpr::src).collect::<Vec<_>>().join(", "))
            }
        }
    }

    /// Every expression in this value, depth first.
    pub fn exprs(&self) -> Vec<&ExprRef> {
        let mut out = vec![];
        self.walk(&mut |v| {
            if let ValueExpr::Expr(e) = v {
                out.push(e);
            }
        });
        out
    }

    /// Every template in this value, depth first.
    pub fn templates(&self) -> Vec<&TemplateRef> {
        let mut out = vec![];
        self.walk(&mut |v| {
            if let ValueExpr::Template(t) = v {
                out.push(t);
            }
        });
        out
    }

    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a ValueExpr)) {
        f(self);
        match self {
            ValueExpr::Object { fields } => fields.values().for_each(|v| v.walk(f)),
            ValueExpr::Array { items } => items.iter().for_each(|v| v.walk(f)),
            _ => {}
        }
    }
}

/// A compiled expression. `asks` binds `__askN` identifiers in the expression to the
/// inline `ask.<person>(...)` calls whose answers they stand for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExprRef {
    pub id: ExprId,
    pub src: String,
    pub ty: Ty,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<(String, AskId)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateRef {
    pub id: TemplateId,
    /// The text, with `{% include %}`s expanded.
    pub src: String,
    /// Where the text came from: `prompts/<step>.md`, or `None` when inline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

// ---------------------------------------------------------------------------------
// People and asks

/// Everyone (or every group) a step can ask, from the `ask:` block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersonDecl {
    pub name: String,
    pub channel: Channel,
    /// The implicit [`USER`] of an agent without an `ask:` block.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
}

impl PersonDecl {
    /// The person as a channel plugin written in another language sees them:
    /// `{"name", "channel", "config"}`, with the config resolved (`$env` filled in).
    /// Only for the host's own plugins: the resolved config may hold secrets.
    pub fn plugin_view(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "channel": self.channel.kind,
            "config": self.channel.config,
        })
    }
}

/// Channel kinds built into the engine and facade. Any other kind is a plugin the host
/// registers (Slack, e-mail, Telegram, ...).
pub mod channel_kind {
    /// `{}`: the app delivers the question (a registered person handler).
    pub const APP: &str = "app";
    /// `pause`: nothing is sent; the run pauses until `resume`.
    pub const PAUSE: &str = "pause";
    /// `cli`: a terminal prompt.
    pub const CLI: &str = "cli";
    /// `http`: POST the question, wait for the answer (retried).
    pub const HTTP: &str = "http";
}

/// How questions reach a person: `ask.<name>.<kind>: <config>`, `{}` (`app`), `pause`
/// or `cli`.
///
/// The config is opaque to the file format: the channel serving `kind` reads it and
/// checks it when the agent is built. `http` takes `url` plus options named like Python
/// requests' keyword arguments (`method`, `params`, `headers`, `timeout`, ...) and
/// `retry`; any other kind (`slack`, `email`, `telegram`, ...) is a plugin the host
/// registers, in Rust or through a binding.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub kind: String,
    /// The config as written (`$env.X` unresolved); covered by the digest.
    pub config_src: Value,
    /// The config with `$env` resolved in every string. Never serialized (it may hold
    /// secrets).
    #[serde(skip, default)]
    pub config: Value,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel").field("kind", &self.kind).field("config", &self.config_src).finish()
    }
}

/// `pick:` of an ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    #[default]
    One,
    Many,
}

/// `need:` when several people are asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    /// The first answer wins.
    #[default]
    Any,
    /// Everyone answers; the result is a record keyed by person.
    All,
}

/// Where an ask's choices come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum ChoiceSource {
    /// The choices of a `one of` type named under `types:`.
    Type { name: String },
    /// `choices: yes/no`.
    YesNo,
    /// A list read from state: `ask.customer("Which draft?", $drafts)`.
    Expr { expr: ExprRef },
    /// Free text only: a ready-made step's field question. The answer is text.
    Text,
}

/// What kind of site an ask is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "site", rename_all = "snake_case")]
pub enum AskSite {
    /// An `ask:` step; the id is the step name.
    Step,
    /// `ask.<person>(...)` inside a value; the id is `<step>.<path>`.
    Inline,
    /// A tool's `confirm:`, asked before every call; the id is `confirm:<tool>`.
    Confirm { tool: String },
    /// A prompt step's ask tool; the id is `<step>.ask`. Each call sets the question,
    /// the person and the options, kept in its request.
    Tool,
    /// A ready-made step's fixed question; the id is the step name (`classify`) or
    /// `<step>.<field>` (`extract`).
    Ready,
}

/// One ask: an `ask:` step, an inline `ask.<person>(...)`, or a tool's `confirm:`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskDecl {
    pub id: AskId,
    pub site: AskSite,
    /// Who is asked: names from `Program::people`.
    pub people: Vec<String>,
    pub need: Need,
    /// For a confirmation, the bindings are the tool's input fields (`$amount`).
    pub question: TemplateRef,
    /// Each person's own question (`ask: { a: "…", b: "…" }`), in file order; a person
    /// missing here gets `question`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub questions: IndexMap<String, TemplateRef>,
    pub choices: ChoiceSource,
    pub pick: Pick,
    pub min: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    pub allow_other: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
    /// Used when the ask times out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// The type of one choice.
    pub choice_ty: Ty,
    /// The type of one person's answer.
    pub answer_ty: Ty,
    /// The type of the ask's result: `answer_ty`, or with `need: all` a record keyed by
    /// person.
    pub result_ty: Ty,
}

// ---------------------------------------------------------------------------------
// Tools

/// How a declared tool runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRunner {
    /// `{}`: the app provides it (or the server config's `provide:`).
    App,
    /// `command: [...]`: a program, input as JSON on stdin, result on stdout.
    Command,
    /// `http: {...}`: the input as a JSON body; a 2xx body is the result.
    Http,
    /// `mcp: {...}`: a tool on an MCP server, over HTTP or started with `command`.
    Mcp,
}

/// One entry of `tools:`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDecl {
    pub name: String,
    /// Shown to the model. `None`: from the app's registration, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `input:`: validates arguments. `None`: from the app's registration, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Ty>,
    pub runner: ToolRunner,
    /// The runner's settings as written (`{command, cwd, env}` / the `http` or `mcp`
    /// map); covered by the digest. `Null` for `App`.
    pub config_src: Value,
    /// The same with `$env` resolved. Never serialized.
    #[serde(skip, default)]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Dur>,
    /// `retries:`; tools are not retried by default.
    pub retries: u32,
    /// `confirm:`: the ask made before every call (`confirm:<tool>` in `Program::asks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<AskId>,
}

impl std::fmt::Debug for ToolDecl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolDecl")
            .field("name", &self.name)
            .field("runner", &self.runner)
            .field("config", &self.config_src)
            .field("timeout", &self.timeout)
            .field("retries", &self.retries)
            .field("confirm", &self.confirm)
            .finish()
    }
}

// ---------------------------------------------------------------------------------
// Models and gateways

/// The `type:` of a gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayKind {
    /// OpenAI-compatible preset for OpenRouter.
    Openrouter,
    /// Anthropic Messages.
    Anthropic,
    /// OpenAI Chat Completions, or any compatible server (`url`).
    Openai,
    /// Cloudflare AI Gateway in front of a provider.
    Cloudflare,
    /// An app-provided function registered under the gateway's name.
    Custom,
}

impl GatewayKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "openrouter" => GatewayKind::Openrouter,
            "anthropic" => GatewayKind::Anthropic,
            "openai" => GatewayKind::Openai,
            "cloudflare" => GatewayKind::Cloudflare,
            "custom" => GatewayKind::Custom,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            GatewayKind::Openrouter => "openrouter",
            GatewayKind::Anthropic => "anthropic",
            GatewayKind::Openai => "openai",
            GatewayKind::Cloudflare => "cloudflare",
            GatewayKind::Custom => "custom",
        }
    }
    pub const ALL: [GatewayKind; 5] = [
        GatewayKind::Openrouter,
        GatewayKind::Anthropic,
        GatewayKind::Openai,
        GatewayKind::Cloudflare,
        GatewayKind::Custom,
    ];
}

/// One gateway: `gateways.<name>`, or one of the defaults (`openrouter`, `anthropic`,
/// `openai`) that exist without a `gateways:` block.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayDecl {
    pub name: String,
    pub kind: GatewayKind,
    /// The settings as written, `type` excluded; covered by the digest.
    pub config_src: serde_json::Map<String, Value>,
    /// The same with `$env` resolved and defaults filled in (`api_key`). Never
    /// serialized.
    #[serde(skip, default)]
    pub config: serde_json::Map<String, Value>,
}

impl std::fmt::Debug for GatewayDecl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayDecl")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("config", &self.config_src)
            .finish()
    }
}

/// One named model (`models.<name>`, or [`DEFAULT_MODEL`] for `model: x`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelDecl {
    pub name: String,
    /// `use:`: the provider's model id.
    pub model: String,
    /// `via:`: a gateway name; default `openrouter`.
    pub gateway: String,
    /// `temperature`, `max_tokens` and other settings passed to the gateway.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub params: serde_json::Map<String, Value>,
    /// Per attempt; default 60s.
    pub timeout: Dur,
    /// Default 2.
    pub retries: u32,
    /// Other named models, tried in order when this one fails.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<String>,
}

/// Default per-attempt model timeout.
pub const DEFAULT_MODEL_TIMEOUT_SECS: u64 = 60;
/// Default model retries.
pub const DEFAULT_MODEL_RETRIES: u32 = 2;

/// Retry policy of a channel or adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub backoff: Backoff,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy { attempts: 0, backoff: Backoff::Exponential }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backoff {
    Exponential,
    Fixed,
}

// ---------------------------------------------------------------------------------
// Limits and checkpoints

/// `limits:`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Step runs per run, all loops included.
    pub max_steps: u32,
    /// Runs of any one step per run, unless the step sets its own `max_runs:`.
    #[serde(default = "default_max_runs")]
    pub max_runs: u32,
    /// Working time per run; waiting for people excluded.
    pub timeout: Dur,
    /// Per step, retries included.
    pub step_timeout: Dur,
    /// Total time including waiting for people.
    pub wait_timeout: Dur,
    pub on_limit: OnLimit,
}

fn default_max_runs() -> u32 {
    5
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_steps: 100,
            max_runs: default_max_runs(),
            timeout: Dur::from_secs(600),
            step_timeout: Dur::from_secs(60),
            wait_timeout: Dur::from_secs(30 * 86_400),
            on_limit: OnLimit::Fail,
        }
    }
}

/// What a run limit does: `limits.on_limit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    /// End the run as failed.
    #[default]
    Fail,
    /// End the run as stopped, with the current result as `partial`.
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    Memory,
    Sqlite,
    Host,
}

/// `checkpoints:`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointConfig {
    pub store: StoreKind,
    /// sqlite file; default `./agenz.db`.
    pub path: Option<String>,
    /// `keep:`: delete finished runs after this long.
    pub keep: Option<Dur>,
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    fn person(kind: &str, config: Value) -> PersonDecl {
        PersonDecl {
            name: "oncall".into(),
            channel: Channel { kind: kind.into(), config_src: json!({"token": "$env.SLACK_TOKEN"}), config },
            implicit: false,
        }
    }

    /// A binding plugin sees the resolved config, never the source.
    #[rstest]
    #[case::plugin(
        "slack",
        json!({"token": "xoxb-1"}),
        json!({"name": "oncall", "channel": "slack", "config": {"token": "xoxb-1"}})
    )]
    #[case::app("app", Value::Null, json!({"name": "oncall", "channel": "app", "config": null}))]
    fn plugin_view(#[case] kind: &str, #[case] config: Value, #[case] want: Value) {
        assert_eq!(person(kind, config).plugin_view(), want);
    }

    #[rstest]
    #[case::openrouter("openrouter", Some(GatewayKind::Openrouter))]
    #[case::cloudflare("cloudflare", Some(GatewayKind::Cloudflare))]
    #[case::old_name("openai_compatible", None)]
    fn gateway_kinds(#[case] s: &str, #[case] want: Option<GatewayKind>) {
        assert_eq!(GatewayKind::parse(s), want);
        if let Some(k) = want {
            assert_eq!(k.as_str(), s);
        }
    }

    /// Secrets in resolved configs never reach the digest or serialized form.
    #[test]
    fn resolved_configs_are_not_serialized() {
        let t = ToolDecl {
            name: "issue_refund".into(),
            description: None,
            input: None,
            runner: ToolRunner::Http,
            config_src: json!({"url": "https://x", "headers": {"A": "{{ $env.T }}"}}),
            config: json!({"url": "https://x", "headers": {"A": "secret"}}),
            timeout: None,
            retries: 0,
            confirm: None,
        };
        let s = serde_json::to_string(&t).unwrap();
        assert!(!s.contains("secret"), "{s}");
        assert!(!format!("{t:?}").contains("secret"));
    }
}
