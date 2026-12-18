//! The validated, compiled form of an agent file.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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

/// A program: everything the engine needs, as plain data. Compiled expressions live
/// beside it in `agenz_expr::Compiled`, indexed by [`ExprId`] / [`TemplateId`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub digest: Digest,
    pub inputs: IndexMap<String, Ty>,
    /// Declared outputs. `None` when the file declares none: the output is then
    /// `{ result: <step value of the last executed step> }`.
    pub outputs: Option<IndexMap<String, Ty>>,
    pub types: TypeTable,
    pub state: IndexMap<String, FieldType>,
    pub gateways: IndexMap<String, GatewayDecl>,
    pub models: IndexMap<String, ModelDecl>,
    pub limits: Limits,
    pub checkpoints: Option<CheckpointConfig>,
    /// The people an agent can ask by name (`ask:<name>(...)`). A plain `ask(...)`
    /// asks the run's caller, who needs no declaration.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub humans: IndexMap<String, HumanDecl>,
    pub tools: IndexMap<String, ToolContract>,
    pub entry: StepId,
    pub steps: IndexMap<StepId, Step>,
    pub asks: IndexMap<AskId, AskDecl>,
    pub trace_content: bool,
    pub requirements: Requirements,
}

impl Program {
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.get(id)
    }

    /// The effective output types: declared outputs, or `{ result: json }`.
    pub fn output_types(&self) -> IndexMap<String, Ty> {
        match &self.outputs {
            Some(o) => o.clone(),
            None => [("result".to_string(), Ty::Json)].into_iter().collect(),
        }
    }

    /// Compute the digest: SHA-256 over the canonical JSON of the program with spans
    /// and the digest field excluded.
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

    /// Whether any `ask` in the program can defer (i.e. the program can pause).
    pub fn can_pause(&self) -> bool {
        !self.asks.is_empty()
    }
}

/// Names the host must provide, collected from their uses.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Requirements {
    pub tools: Vec<String>,
    pub handlers: Vec<String>,
    pub adapters: Vec<String>,
}

/// One step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub id: StepId,
    pub kind: StepKind,
    pub timeout: Option<Dur>,
    pub on_timeout: Option<OnLimit>,
    #[serde(rename = "loop")]
    pub loop_spec: Option<LoopSpec>,
    pub next: Option<Target>,
    /// Asks evaluated in this step's ask phase, in source order.
    pub asks: Vec<AskId>,
    #[serde(skip, default)]
    pub span: Span,
}

impl Step {
    pub fn type_name(&self) -> &'static str {
        self.kind.type_name()
    }
}

/// Where control goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum Target {
    Step { step: StepId },
    End,
    Return,
    Call { target: StepId, then: Option<StepId> },
}

impl Target {
    pub fn step(id: impl Into<StepId>) -> Self {
        Target::Step { step: id.into() }
    }
    /// The step ids this target mentions.
    pub fn step_ids(&self) -> Vec<&StepId> {
        match self {
            Target::Step { step } => vec![step],
            Target::Call { target, then } => {
                let mut v = vec![target];
                if let Some(t) = then {
                    v.push(t);
                }
                v
            }
            _ => vec![],
        }
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Step { step } => write!(f, "{step}"),
            Target::End => f.write_str("end"),
            Target::Return => f.write_str("return"),
            Target::Call { target, then: Some(t) } => write!(f, "call {target} then {t}"),
            Target::Call { target, then: None } => write!(f, "call {target}"),
        }
    }
}

/// What happens when a limit is hit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    Fail,
    End,
    Goto(StepId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopSpec {
    pub max_visits: u32,
    pub on_limit: OnLimit,
}

/// The kind-specific part of a step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepKind {
    Llm(LlmStep),
    Classify(ClassifyStep),
    Match(MatchStep),
    Tool(ToolStep),
    Custom(CustomStep),
    Parallel(ParallelStep),
    Map(MapStep),
    End(EndStep),
}

impl StepKind {
    pub fn type_name(&self) -> &'static str {
        match self {
            StepKind::Llm(_) => "llm",
            StepKind::Classify(_) => "classify",
            StepKind::Match(_) => "match",
            StepKind::Tool(_) => "tool",
            StepKind::Custom(_) => "custom",
            StepKind::Parallel(_) => "parallel",
            StepKind::Map(_) => "map",
            StepKind::End(_) => "end",
        }
    }

    /// The field this step writes through `output:`, if any.
    pub fn output(&self) -> Option<&OutputRef> {
        match self {
            StepKind::Llm(s) => s.output.as_ref(),
            StepKind::Classify(s) => s.output.as_ref(),
            StepKind::Match(s) => s.output.as_ref(),
            StepKind::Tool(s) => s.output.as_ref(),
            StepKind::Parallel(s) => s.output.as_ref(),
            StepKind::Map(s) => s.output.as_ref(),
            StepKind::Custom(_) | StepKind::End(_) => None,
        }
    }

    /// The cases of a branching step.
    pub fn cases(&self) -> Option<&Cases> {
        match self {
            StepKind::Classify(s) => Some(&s.cases),
            StepKind::Match(s) => Some(&s.cases),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LlmStep {
    pub model: String,
    pub system: Option<TemplateRef>,
    pub prompt: Option<TemplateRef>,
    pub input: Option<ValueExpr>,
    pub tools: Vec<String>,
    pub max_tool_rounds: u32,
    pub response: Option<Ty>,
    pub output: Option<OutputRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassifyStep {
    pub model: String,
    pub input: ValueExpr,
    pub classes: String,
    pub descriptions: IndexMap<String, String>,
    pub min_confidence: Option<f64>,
    pub on_low_confidence: Option<Target>,
    pub output: Option<OutputRef>,
    pub cases: Cases,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchStep {
    pub on: ValueExpr,
    pub cases: Cases,
    pub output: Option<OutputRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolStep {
    pub tool: String,
    pub input: ValueExpr,
    pub output: Option<OutputRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomStep {
    pub handler: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParallelStep {
    pub branches: Vec<Target>,
    pub join: Join,
    pub on_error: OnError,
    pub output: Option<OutputRef>,
    /// Static type of each branch's result (for `output`).
    pub result_ty: Ty,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapStep {
    pub over: ValueExpr,
    /// The branch-local binding name (without `$`).
    pub binding: String,
    pub body: Target,
    pub max_concurrency: u32,
    pub on_error: OnError,
    pub output: Option<OutputRef>,
    /// Static type of one body result.
    pub result_ty: Ty,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EndStep {
    /// Output name -> value. Empty with `implicit` means "from state fields".
    pub output: IndexMap<String, ValueExpr>,
    pub implicit: bool,
}

/// Cases of a `match` or `classify`: keys are variant names, `true`/`false` or `custom`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Cases {
    pub arms: IndexMap<String, Target>,
    pub wildcard: Option<Target>,
}

impl Cases {
    pub fn target_for(&self, key: &str) -> Option<&Target> {
        self.arms.get(key).or(self.wildcard.as_ref())
    }
    pub fn targets(&self) -> impl Iterator<Item = &Target> {
        self.arms.values().chain(self.wildcard.iter())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    All,
    First,
    AtLeast(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    FailFast,
    Collect,
}

/// The state field an `output:` writes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputRef {
    pub field: String,
}

/// A value position: literal JSON, a CEL expression, a template, or a structure of them.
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

    fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a ValueExpr)) {
        f(self);
        match self {
            ValueExpr::Object { fields } => fields.values().for_each(|v| v.walk(f)),
            ValueExpr::Array { items } => items.iter().for_each(|v| v.walk(f)),
            _ => {}
        }
    }
}

/// A compiled expression reference. `asks` binds `__askN` identifiers in the
/// expression to the asks whose answers they stand for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExprRef {
    pub id: ExprId,
    pub src: String,
    pub ty: Ty,
    pub asks: Vec<(String, AskId)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateRef {
    pub id: TemplateId,
    pub src: String,
}

/// Human input selection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectMode {
    One,
    Many,
}

/// Where an ask's choices come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum ChoiceSource {
    /// The variants of a declared sum type.
    Type { name: String },
    /// A list from state.
    Expr { expr: ExprRef },
}

/// One `ask(...)` site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskDecl {
    pub id: AskId,
    pub step: StepId,
    pub question: TemplateRef,
    pub choices: ChoiceSource,
    pub select: SelectMode,
    pub min: u32,
    pub max: Option<u32>,
    pub custom: bool,
    /// Who is asked: [`CALLER`] for a plain `ask(...)`, else a name from `humans:`.
    pub to: String,
    pub timeout: Option<Dur>,
    pub default: Option<Value>,
    /// The type of one choice.
    pub choice_ty: Ty,
    /// The type of a valid answer.
    pub answer_ty: Ty,
}

/// Who a plain `ask(...)` asks: the caller of the run (whoever started or resumes it).
pub const CALLER: &str = "caller";

/// A person (or team, or system acting for people) declared under `humans:`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HumanDecl {
    pub name: String,
    /// How questions reach them: the one key under `humans.<name>`. `None`: the host
    /// answers through a registered handler, or the run pauses until `resume` brings
    /// the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<Channel>,
}

impl HumanDecl {
    /// The channel kind (`http`, `slack`, ...), if the person has a channel.
    pub fn channel_kind(&self) -> Option<&str> {
        self.channel.as_ref().map(|c| c.kind.as_str())
    }

    /// The person as a channel plugin written in another language sees them:
    /// `{"name", "channel", "config"}`, with the config resolved (`$env` filled in).
    /// Only for the host's own plugins: the resolved config may hold secrets.
    pub fn plugin_view(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "channel": self.channel_kind(),
            "config": self.channel.as_ref().map(|c| c.config.clone()).unwrap_or(serde_json::Value::Null),
        })
    }
}

/// How questions reach a person: `humans.<name>.<kind>: <config>`.
///
/// The config is opaque to the file format: the channel serving `kind` reads it and
/// checks it when the agent is built. `http` is built in (its config holds the request
/// options, named like Python requests' keyword arguments: `url`, `method`, `params`,
/// `headers`, `timeout`, ...); any other kind (`slack`, `telegram`, `whatsapp`,
/// `email`, ...) is a plugin the host registers, in Rust or through a binding.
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

/// A built-in or custom gateway adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    OpenaiCompatible,
    Anthropic,
    Openrouter,
    CloudflareAiGateway,
    Custom,
}

impl AdapterKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "openai_compatible" => AdapterKind::OpenaiCompatible,
            "anthropic" => AdapterKind::Anthropic,
            "openrouter" => AdapterKind::Openrouter,
            "cloudflare_ai_gateway" => AdapterKind::CloudflareAiGateway,
            "custom" => AdapterKind::Custom,
            _ => return None,
        })
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            AdapterKind::OpenaiCompatible => "openai_compatible",
            AdapterKind::Anthropic => "anthropic",
            AdapterKind::Openrouter => "openrouter",
            AdapterKind::CloudflareAiGateway => "cloudflare_ai_gateway",
            AdapterKind::Custom => "custom",
        }
    }
}

/// A gateway declaration.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct GatewayDecl {
    pub name: String,
    pub adapter: AdapterKind,
    /// Config as written (`$env.X` unresolved). This is what the digest covers, so
    /// rotating a key does not invalidate checkpoints.
    pub config_src: Map<String, Value>,
    /// Config with `$env` resolved. Never serialized (it may hold secrets).
    #[serde(skip, default)]
    pub config: Map<String, Value>,
    pub handler: Option<String>,
}

impl std::fmt::Debug for GatewayDecl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayDecl")
            .field("name", &self.name)
            .field("adapter", &self.adapter)
            .field("config", &self.config_src)
            .field("handler", &self.handler)
            .finish()
    }
}

/// A model alias.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelDecl {
    pub alias: String,
    pub primary: ModelTarget,
    pub params: Map<String, Value>,
    pub timeout: Option<Dur>,
    pub retry: RetryPolicy,
    pub fallback: Vec<ModelTarget>,
}

impl ModelDecl {
    /// Primary then fallbacks.
    pub fn targets(&self) -> impl Iterator<Item = &ModelTarget> {
        std::iter::once(&self.primary).chain(self.fallback.iter())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTarget {
    pub gateway: String,
    pub model: String,
}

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

/// Run limits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub max_steps: u32,
    pub on_limit: OnLimit,
    pub run: Dur,
    pub step: Dur,
    pub wall: Dur,
    pub on_timeout: OnLimit,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_steps: 100,
            on_limit: OnLimit::Fail,
            run: Dur::from_secs(600),
            step: Dur::from_secs(60),
            wall: Dur::from_secs(30 * 86_400),
            on_timeout: OnLimit::Fail,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    Memory,
    Sqlite,
    Host,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointConfig {
    pub store: StoreKind,
    pub path: Option<String>,
    pub retention: Option<Dur>,
}

/// A tool contract from `requires.tools`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolContract {
    pub name: String,
    pub description: Option<String>,
    pub input: Ty,
    pub output: Ty,
    pub side_effects: bool,
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    fn person(channel: Option<(&str, Value)>) -> HumanDecl {
        HumanDecl {
            name: "oncall".into(),
            channel: channel.map(|(kind, config)| Channel {
                kind: kind.into(),
                config_src: json!({"token": "$env.SLACK_TOKEN"}),
                config,
            }),
        }
    }

    /// A binding plugin sees the resolved config, never the source.
    #[rstest]
    #[case::with_channel(
        Some(("slack", json!({"token": "xoxb-1"}))),
        json!({"name": "oncall", "channel": "slack", "config": {"token": "xoxb-1"}})
    )]
    #[case::without_channel(None, json!({"name": "oncall", "channel": null, "config": null}))]
    fn plugin_view(#[case] channel: Option<(&str, Value)>, #[case] want: Value) {
        assert_eq!(person(channel).plugin_view(), want);
    }
}
