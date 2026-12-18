# 02 — Core types

The types below are the contract between crates. `agenz-model` and `agenz-ports` are
public API (checked by `cargo-semver-checks`); everything else may change freely.
Runtime values are `serde_json::Value` everywhere: the wire format, checkpoints, bindings
and the expression evaluator all share one representation, so nothing is converted twice.

## 1. Identifiers and small values (`model::ids`, `model::duration`)

```rust
pub struct RunId(Uuid);                  // UUID v7, Display = hyphenated
pub struct StepId(Arc<str>);             // [A-Za-z_][A-Za-z0-9_]*
pub struct AskId(Arc<str>);              // "<step>.<field path>.ask[.<n>]", e.g. "send.input.body.ask"
pub struct AskKey { ask: AskId, branch: Option<u32> }   // Display: "send.input.body.ask" or "...ask#2"
pub struct Digest(String);               // "sha256:<hex>" of the canonical program
pub struct Dur(std::time::Duration);     // parses "500ms" "30s" "5m" "2h" "7d"
```

## 2. Types and reducers (`model::types`, `model::reducer`)

```rust
pub enum Ty {
    Bool, Int, Number, String, Json, Null,
    Optional(Box<Ty>),
    List(Box<Ty>),                       // JSON array (value view of list<T> and set<T>)
    Map(Box<Ty>, Box<Ty>),               // key: String | Named(unit-only sum); JSON object
    Record(Arc<RecordTy>),               // inline record
    Named(TypeName),                     // declared record or sum (allows recursion)
    OrCustom(Box<Ty>),                   // One<T> with custom: T | {"custom": string}
    Result(Box<Ty>),                     // {"Ok": T} | {"Err": RunError}
}
pub struct RecordTy { pub fields: IndexMap<String, Ty> }          // Optional(..) fields may be absent
pub enum TypeDef { Record(RecordTy), Sum(SumTy) }
pub struct SumTy { pub variants: IndexMap<String, Option<RecordTy>> }
pub struct TypeTable { pub defs: IndexMap<String, TypeDef> }

impl TypeTable {
    /// Check `value` against `ty` and return its normalized form
    /// (ints from integral floats, sets in canonical order, absent optionals).
    pub fn conform(&self, ty: &Ty, value: Value) -> Result<Value, TypeErr>;
    pub fn assignable(&self, from: &Ty, to: &Ty) -> bool;   // Int ≤ Number, T ≤ T?, X ≤ Json, Null ≤ T?
    pub fn sum(&self, name: &str) -> Option<&SumTy>;
}
pub struct TypeErr { pub path: String, pub expected: String, pub found: String }

pub enum NumTy { Int, Number }
pub enum FieldType {
    Last(Ty), List(Ty), Set(Ty), Sum(NumTy), Max(NumTy), Min(NumTy),
    Map { key: Ty, inner: Box<FieldType> },
}
impl FieldType {
    pub fn value_ty(&self) -> Ty;                 // what `$field` reads as
    pub fn identity(&self) -> Option<Value>;      // [] / 0 / {} / None (unset)
    pub fn commutative(&self) -> bool;
    pub fn idempotent(&self) -> bool;
    pub fn accepts(&self, types: &TypeTable, written: &Ty) -> bool;       // static write check
    pub fn combine(&self, types: &TypeTable, current: Option<Value>, write: Value)
        -> Result<Value, TypeErr>;                                        // dynamic write
}
```

Write shapes: `last<T>` takes `T`; `sum/max/min<N>` take `N`; `list<T>` and `set<T>` take
`T` (one item) or `list<T>` (append / union all); `map<K,R>` takes an object whose values
are writes for `R`. Laws table is the spec's, encoded once in `FieldType`.

## 3. Program (`model::program`)

```rust
pub struct Program {
    pub name: String, pub version: Option<String>, pub digest: Digest,
    pub inputs: IndexMap<String, Ty>, pub outputs: IndexMap<String, Ty>,
    pub types: TypeTable,
    pub state: IndexMap<String, FieldType>,
    pub gateways: IndexMap<String, GatewayDecl>,
    pub models: IndexMap<String, ModelDecl>,
    pub limits: Limits,
    pub checkpoints: Option<CheckpointConfig>,
    pub humans: IndexMap<String, HumanDecl>,     // `humans:`; asked with ask:<name>(...)
    pub tools: IndexMap<String, ToolContract>,
    pub entry: StepId,
    pub steps: IndexMap<StepId, Step>,
    pub asks: IndexMap<AskId, AskDecl>,
    pub trace_content: bool,
    pub requirements: Requirements,              // tools, handlers, custom adapters
}

pub const CALLER: &str = "caller";               // who a plain ask(...) asks
pub struct HumanDecl { pub name: String, pub channel: Option<Channel> }
pub struct Channel {                             // humans.<name>.<kind>: <config>
    pub kind: String,                            // "http" (built in), "slack", ... (plugins)
    pub config_src: Value,                       // as written (digest); opaque to the loader,
    #[serde(skip)] pub config: Value,            // except that `http` needs a `url`; $env resolved
}

pub struct Step {
    pub id: StepId, pub kind: StepKind,
    pub timeout: Option<Dur>, pub on_timeout: Option<OnLimit>,
    pub loop_spec: Option<LoopSpec>, pub next: Option<Target>,
    pub asks: Vec<AskId>,                        // in evaluation order
    pub span: Span,
}
pub enum Target { Step(StepId), End, Return, Call { target: StepId, then: Option<StepId> } }
pub enum OnLimit { Fail, End, Goto(StepId) }
pub struct LoopSpec { pub max_visits: u32, pub on_limit: OnLimit }

pub enum StepKind {
    Llm(LlmStep), Classify(ClassifyStep), Match(MatchStep), Tool(ToolStep),
    Custom(CustomStep), Parallel(ParallelStep), Map(MapStep), End(EndStep),
}
pub struct LlmStep { pub model: String, pub system: Option<TemplateRef>, pub prompt: Option<TemplateRef>,
    pub input: Option<ValueExpr>, pub tools: Vec<String>, pub max_tool_rounds: u32,
    pub response: Option<Ty>, pub output: Option<OutputRef> }
pub struct ClassifyStep { pub model: String, pub input: ValueExpr, pub classes: String,
    pub descriptions: IndexMap<String, String>, pub min_confidence: Option<f64>,
    pub on_low_confidence: Option<Target>, pub output: Option<OutputRef>, pub cases: Cases }
pub struct MatchStep { pub on: ValueExpr, pub cases: Cases, pub output: Option<OutputRef> }
pub struct ToolStep { pub tool: String, pub input: ValueExpr, pub output: Option<OutputRef> }
pub struct CustomStep { pub handler: String }
pub struct ParallelStep { pub branches: Vec<Target>, pub join: Join, pub on_error: OnError,
    pub output: Option<OutputRef> }
pub struct MapStep { pub over: ValueExpr, pub binding: String, pub body: Target,
    pub max_concurrency: u32, pub on_error: OnError, pub output: Option<OutputRef> }
pub struct EndStep { pub output: IndexMap<String, ValueExpr> }

pub struct Cases { pub arms: IndexMap<String, Target>, pub wildcard: Option<Target> }
pub enum Join { All, First, AtLeast(u32) }
pub enum OnError { FailFast, Collect }
pub struct OutputRef { pub field: String }

/// A value position: literal JSON, a CEL expression, a template, or a structure of them.
pub enum ValueExpr {
    Literal(Value), Expr(ExprRef), Template(TemplateRef),
    Object(IndexMap<String, ValueExpr>), Array(Vec<ValueExpr>),
}
pub struct ExprRef { pub id: ExprId, pub src: String, pub ty: Ty, pub asks: Vec<(String, AskId)> }
pub struct TemplateRef { pub id: TemplateId, pub src: String }

pub struct AskDecl { pub id: AskId, pub step: StepId, pub question: TemplateRef,
    pub choices: ChoiceSource, pub select: SelectMode, pub min: u32, pub max: Option<u32>,
    pub custom: bool, pub to: String /* CALLER or a declared name */, pub timeout: Option<Dur>, pub default: Option<Value>,
    pub choice_ty: Ty, pub answer_ty: Ty }
pub enum ChoiceSource { Type(String), Expr(ExprRef) }

pub struct GatewayDecl { pub name: String, pub adapter: AdapterKind,
    pub config: IndexMap<String, Value>, pub handler: Option<String> }
pub enum AdapterKind { OpenAiCompatible, Anthropic, OpenRouter, CloudflareAiGateway, Custom }
pub struct ModelDecl { pub alias: String, pub primary: ModelTarget, pub params: Map<String, Value>,
    pub timeout: Option<Dur>, pub retry: RetryPolicy, pub fallback: Vec<ModelTarget> }
pub struct ModelTarget { pub gateway: String, pub model: String }
pub struct RetryPolicy { pub attempts: u32, pub backoff: Backoff }    // default 0 attempts
pub enum Backoff { Exponential, Fixed }

pub struct Limits { pub max_steps: u32, pub on_limit: OnLimit, pub run: Dur, pub step: Dur,
    pub wall: Dur, pub on_timeout: OnLimit }                         // 100, fail, 10m, 60s, 30d, fail
pub struct CheckpointConfig { pub store: StoreKind, pub path: Option<String>, pub retention: Option<Dur> }
pub struct ToolContract { pub name: String, pub description: Option<String>, pub input: Ty,
    pub output: Ty, pub side_effects: bool }
```

The program is pure data and `Serialize`; the digest is SHA-256 of its canonical JSON with
`span`s and `digest` excluded, so whitespace and comments do not change it.

## 4. Expressions (`agenz-expr`)

```rust
pub struct TypeEnv<'a> {
    pub types: &'a TypeTable,
    pub state: &'a IndexMap<String, Ty>,          // field value types
    pub input: &'a IndexMap<String, Ty>,
    pub steps: &'a [StepId],                      // for $run.visits.<step>
    pub locals: IndexMap<String, Ty>,             // map `as` binding, ask results (__ask0…)
    pub narrowed: IndexMap<String, String>,       // field path -> variant (match-case scope)
}
pub struct Compiler { /* accumulates */ }
impl Compiler {
    pub fn expr(&mut self, src: &str, env: &TypeEnv) -> Result<(ExprId, Ty), Vec<ExprDiag>>;
    pub fn template(&mut self, src: &str, env: &TypeEnv) -> Result<TemplateId, Vec<ExprDiag>>;
    pub fn finish(self) -> Compiled;
}
pub fn extract_asks(src: &str) -> Result<(String, Vec<AskCall>), ExprDiag>;  // rewrites ask(...) to __askN

pub struct Compiled { /* checked ASTs + minijinja Environment<'static> */ }
impl Compiled {
    pub fn eval(&self, id: ExprId, scope: &dyn Scope) -> Result<Value, EvalError>;
    pub fn render(&self, id: TemplateId, scope: &dyn Scope) -> Result<String, EvalError>;
}
pub trait Scope {
    fn field(&self, name: &str) -> Option<Value>;  // None = unset
    fn input(&self) -> &Value;
    fn run(&self) -> Value;                         // {id, steps, caller, visits}
    fn env(&self, name: &str) -> Option<String>;
    fn local(&self, name: &str) -> Option<Value>;
}
```

## 5. Chat (`model::chat`)

```rust
pub struct ChatRequest { pub model: String, pub messages: Vec<Message>, pub tools: Vec<ToolSpec>,
    pub response_format: Option<ResponseFormat>, pub params: Map<String, Value>, pub stream: bool }
pub struct Message { pub role: Role, pub parts: Vec<Part> }      // System | User | Assistant | Tool
pub enum Part { Text { text: String },
    ToolCall { id: String, name: String, arguments: Value },
    ToolResult { call_id: String, content: Value, is_error: bool } }
pub struct ToolSpec { pub name: String, pub description: Option<String>, pub input_schema: Value }
pub struct ResponseFormat { pub name: String, pub schema: Value }
pub struct ChatResponse { pub message: Message, pub usage: Option<Usage>, pub finish: Finish,
    pub model: Option<String> }
pub enum Finish { Stop, ToolCalls, Length, ContentFilter, Other(String) }
pub struct Caps { pub tools: bool, pub json_schema: bool, pub vision: bool, pub streaming: bool }
pub struct Usage { pub input_tokens: u64, pub output_tokens: u64, pub cost_usd: Option<f64> }
```

## 6. Human input (`model::ask`)

```rust
pub struct AskRequest {
    pub ask_id: AskId, pub key: String,           // key = AskKey display (branch-qualified)
    pub run_id: RunId, pub step: StepId, pub branch: Option<u32>, pub to: String,
    pub question: String, pub choices: Vec<Choice>, pub select: SelectMode,
    pub min: u32, pub max: Option<u32>, pub custom: bool,
    pub answer_schema: Value,                     // JSON Schema of a valid answer
    pub deadline_ms: Option<u64>,                 // unix ms
}
pub struct Choice { pub value: Value, pub label: String, pub description: Option<String>,
    pub form: Option<Value> }                     // JSON Schema of the payload for payload variants
pub enum SelectMode { One, Many }
```

## 7. Events, results, checkpoints

```rust
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunStarted { run_id: RunId, agent: String },
    StepStarted { step: StepId, branch: Option<u32> },
    Token { step: StepId, branch: Option<u32>, text: String },
    ToolCalled { step: StepId, branch: Option<u32>, tool: String, call_id: String,
                 input: Value, output: Option<Value>, error: Option<String> },
    StateUpdated { field: String, value: Value },
    AskPending { request: AskRequest },
    StepEnded { step: StepId, branch: Option<u32>, duration_ms: u64 },
    RunEnded { result: RunResult },
}
pub struct EventEnvelope { pub v: u32 /* =1 */, pub seq: u64, pub run_id: RunId, #[serde(flatten)] pub event: Event }

pub enum RunStatus { Running, Paused, Completed, Failed, Stopped }
pub struct RunResult { pub run_id: RunId, pub agent: String, pub status: RunStatus,
    pub output: Option<Map<String, Value>>, pub partial: Option<Map<String, Value>>,
    pub pending: Vec<AskRequest>, pub error: Option<RunError>, pub meta: RunMeta }
pub struct RunMeta { pub steps: u32, pub visits: IndexMap<String, u32>, pub active_time_ms: u64,
    pub usage: Usage, pub stopped_by: Option<String> }
pub struct RunError { pub kind: ErrorKind, pub message: String, pub step: Option<StepId> }

pub struct Checkpoint {
    pub schema_version: u32,                      // 1
    pub agent: AgentRef,                          // name, version, digest
    pub run_id: RunId, pub version: u64,          // CAS counter
    pub status: RunStatus,
    pub input: Value, pub state: IndexMap<String, Value>,
    pub cursor: Cursor,
    pub visits: IndexMap<String, u32>, pub steps_executed: u32,
    pub active_time_ms: u64, pub started_at_ms: u64, pub updated_at_ms: u64,
    pub pending: Vec<AskRequest>, pub answers: IndexMap<String, Value>,
    pub usage: Usage, pub limit_jumped: bool, pub caller: Option<String>,
    pub result: Option<RunResult>,
}
pub enum Cursor { At { step: StepId, stack: Vec<StepId> }, Fork(ForkState), Finished }
pub struct ForkState { pub step: StepId, pub stack: Vec<StepId>, pub branches: Vec<BranchState> }
pub struct BranchState { pub index: u32, pub status: BranchStatus, pub at: Option<StepId>,
    pub stack: Vec<StepId>, pub writes: Vec<Write>, pub locals: IndexMap<String, Value>,
    pub answers: IndexMap<String, Value>, pub result: Option<Value>, pub error: Option<RunError> }
pub enum BranchStatus { Pending, Running, Paused, Succeeded, Failed, Cancelled }
pub struct StatePatch { pub writes: Vec<Write> }
pub struct Write { pub field: String, pub value: Value }
```

## 8. Ports (`agenz-ports`)

```rust
pub struct Cx {
    pub run_id: RunId, pub step: StepId, pub branch: Option<u32>, pub attempt: u32,
    pub deadline: Option<Instant>, pub deadline_ms: Option<u64>,
    pub cancel: CancellationToken, pub trace: TraceContext,     // W3C trace/span ids
}

#[async_trait]
pub trait Host: Send + Sync {
    fn registry(&self) -> Registry;               // names (and signatures) the host provides
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError>;
    async fn run_custom(&self, handler: &str, view: StateView, cx: &Cx) -> Result<StatePatch, HostError>;
    async fn ask_human(&self, req: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;  // req.to
    async fn custom_llm(&self, handler: &str, req: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError>;
}
pub enum HumanReply { Answer(Value), Defer }

/// How questions reach people of one channel kind; `http` is built in (agenz-tools).
#[async_trait]
pub trait HumanChannel: Send + Sync {
    fn kind(&self) -> &str;                                               // e.g. "slack"
    fn check(&self, person: &HumanDecl) -> Result<(), String> { Ok(()) }  // at build
    async fn ask(&self, person: &HumanDecl, req: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;
}
// Binding plugins (Python, Node) are wrapped in a HumanChannel by their binding; they get
// HumanDecl::plugin_view() = {"name", "channel", "config"} (config resolved).
pub struct StateView { pub state: Map<String, Value>, pub input: Map<String, Value>, pub run_id: RunId }

#[async_trait]
pub trait LlmAdapter: Send + Sync {
    fn caps(&self, model: &str) -> Option<Caps>;  // None: unknown (assumed capable, warning)
    async fn chat(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>)
        -> Result<ChatResponse, GatewayError>;
}
pub type TokenSink = Arc<dyn Fn(&str) + Send + Sync>;

#[async_trait]
pub trait CheckpointStore: Send + Sync {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError>;
    /// Compare-and-set: succeeds only if the stored version equals `expected`
    /// (None = must not exist). Stores `cp` (whose version is expected+1).
    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError>;
    async fn purge(&self, terminal_before_ms: u64) -> Result<u64, StoreError>;
    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError>;
    fn watch(&self, _run: RunId) -> Option<BoxStream<'static, Checkpoint>> { None }
}
pub trait Clock: Send + Sync { fn now_ms(&self) -> u64; }
```

## 9. Engine and facade

As built. Section 3's `Program` also carries `description: Option<String>` (D-31), and
`outputs: Option<IndexMap<String, Ty>>` (`None` means `{ result: json }`, D-10).
Checkpoint cursors hold a call stack of `Frame { then: Option<StepId>, caller: StepId }`.
A `GatewayDecl` keeps `config_src` (as written, covered by the digest) apart from
`config` (`$env` resolved, never serialized).

```rust
// agenz-engine
pub struct Engine;                                   // cheap Clone (Arc<Inner>)
pub struct EngineOptions {
    pub persist_every_step: bool,                    // facade: on unless the store is memory
    pub mocks: Option<Arc<dyn StepMocks>>,           // tests / `agenz run --mocks`
    pub env: EnvFn,                                  // $env lookups at run time
    pub clock: Arc<dyn Clock>,
    pub abandon_after: Duration,
}
pub trait StepMocks: Send + Sync {                   // replaces llm/classify model calls
    fn reply(&self, step: &str, visit: u32) -> Option<MockReply>;
    fn strict(&self) -> bool { true }                // unmocked step = error
}
pub struct RunOptions { pub run_id: Option<RunId>, pub events: Option<EventSink>,
    pub cancel: Option<CancellationToken>, pub allow_upgrade: bool }
impl Engine {
    pub fn new(program: Arc<Program>, compiled: Arc<Compiled>,
               adapters: HashMap<String, Arc<dyn LlmAdapter>>,      // by gateway name
               host: Arc<dyn Host>, store: Arc<dyn CheckpointStore>, opts: EngineOptions) -> Self;
    pub fn validate_input(&self, input: Value) -> Result<Value, EngineError>;
    pub async fn start(&self, input: Value, opts: RunOptions) -> Result<RunResult, EngineError>;
    pub async fn resume(&self, run: RunId, answers: Map<String, Value>, opts: RunOptions) -> Result<RunResult, EngineError>;
    pub async fn tick(&self, run: RunId, opts: RunOptions) -> Result<RunResult, EngineError>;   // D-41
    pub async fn cancel(&self, run: RunId) -> Result<Option<RunResult>, EngineError>;          // paused runs
    pub async fn get(&self, run: RunId) -> Result<Option<RunResult>, EngineError>;
    pub async fn wait(&self, run: RunId, timeout: Duration, poll: Duration) -> Result<Option<RunResult>, EngineError>;
}
pub enum EngineError { InvalidInput(String), UnknownRun(RunId), NotPaused { run_id, status },
    InvalidAnswer { key, message }, IncompatibleCheckpoint(String), WrongAgent(RunId, String), Store(StoreError) }

// agenz (facade)
pub struct AgentBuilder;   // from_file | from_source(src, origin); checkpoints(Checkpoints); host(Arc<dyn Host>)…;
                           // tool/handler/ask/llm(closure); channel(Arc<dyn HumanChannel>);
                           // answer_all(host); answer_first(host);
                           // fallback_humans(host);
                           // env(EnvFn) | env_map(..); mocks(..); adapter(gateway, Arc<dyn LlmAdapter>);
                           // clock(..); skip_registration_check(); lenient_env(); poll_interval(..); build()
pub struct Agent;          // cheap Clone: program, warnings, store, engine,
                           // run/run_with, stream/stream_with -> RunStream, resume/resume_with, stream_resume,
                           // cancel, get, wait, purge_expired
pub struct RunStream;      // futures::Stream<Item = EventEnvelope>; run_id(), cancel(), result().await
pub enum Checkpoints { Default, Uri(String), Store(Arc<dyn CheckpointStore>) }
pub enum AgentError { Io(String), Load(LoadErrors), Registration(RegistrationError), Config(String), Engine(EngineError) }
pub struct RegistrationError { agent, missing_tools, missing_handlers, missing_adapters, missing_channels, unknown_humans }
pub mod host;     // FnHost (closure table), ChannelHost (people with a channel), CompositeHost (who answers each ask)
pub mod files;    // prompt_reader(base), agent_dir(file): the `prompts:` directory
pub mod testing;  // Mocks, StepMockTable, MockHost, TestFile, discover, run_all, run_case, matches, yaml_value
// re-exports: model, ports, gateways, stores, tools, load/validate/mermaid, FILE_SCHEMA
```
