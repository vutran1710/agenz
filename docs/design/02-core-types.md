# 02 — Core types

The types below are the contract between crates. `agenz-model` and `agenz-ports` are
public API (checked by `cargo-semver-checks`); everything else may change freely.
Runtime values are `serde_json::Value` everywhere: the wire format, checkpoints, bindings
and the expression evaluator all share one representation, so nothing is converted twice.

## 1. Identifiers and small values (`model::ids`, `model::duration`)

```rust
pub struct RunId(Uuid);                  // UUID v7, Display = hyphenated
pub struct StepId(Arc<str>);             // [A-Za-z_][A-Za-z0-9_]*
pub struct AskId(Arc<str>);              // the asking step ("refund"), "<step>.<path>" for an inline
                                         // ask ("send.with.body"), "confirm:<tool>" for a confirmation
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
    OrCustom(Box<Ty>),                   // an ask with allow_other: T | {"other": text}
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
    pub name: String, pub version: Option<String>, pub description: Option<String>, pub digest: Digest,
    pub types: TypeTable,                        // `types:`, plus `<step>.categories` per `type: classify` step, `guard.verdict`
    pub state: IndexMap<String, FieldType>,      // every field: step names, `save:` targets, `state:`
    pub gateways: IndexMap<String, GatewayDecl>,
    pub models: IndexMap<String, ModelDecl>,     // `model:` is the one model `default`
    pub limits: Limits,
    pub checkpoints: Option<CheckpointConfig>,
    pub people: IndexMap<String, PersonDecl>,    // `ask:`; without it the implicit `user`
    pub tools: IndexMap<String, ToolDecl>,
    pub handlers: Vec<String>,                   // `run:` names
    pub steps: IndexMap<StepId, Step>,           // the first step is where runs start
    pub asks: IndexMap<AskId, AskDecl>,
    pub trace_content: bool,
    pub requirements: Requirements,              // what the app must provide: tools, handlers, people, adapters
}
pub const USER: &str = "user";

pub struct Step {
    pub id: StepId, pub action: Action,
    pub save: Option<String>,                    // default the step name; None for routing and return
    pub next: Next, pub match_on: Option<MatchOn>, pub wait: Wait,
    pub checks: Vec<Check>,
    pub timeout: Option<Dur>, pub on_error: OnError,
    pub say_before: Vec<SayHook>, pub say: Vec<SayHook>,   // hooks: before the action, after the step
    pub on_error_say: Vec<SayHook>,              // `on_error: { to, say }`: told as the target starts
    pub reads: Vec<String>,                      // fields read anywhere in the step (parallel waits)
    pub result_ty: Ty, pub span: Span,
}
pub enum Action {
    Prompt(PromptAction),                        // prompt, system, model, tools, asks, says (people tools),
                                                 // max_tool_rounds, returns
    Tool(ToolAction),                            // tool, with
    Ready(ReadyAction),                          // `type:`: kind (classify, extract, guard, reply, summarize), from, model
    Ask(AskAction),                              // the AskDecl id
    Run(RunAction),                              // handler, with
    Return { value: ValueExpr },
    Route,                                       // only match: + next:, or only hooks
}
pub enum Next { Default { to: Option<StepId> }, To { target: Target }, Cases { cases: Vec<Case> } }
pub enum Target { Step { step: StepId }, End,
    Parallel { branches: Vec<StepId>, join: StepId, may_write: Vec<Vec<String>> } }
pub struct Case { pub pattern: Pattern, pub label: String, pub target: Target, pub description: Option<String>,
    pub say: Vec<SayHook> }                      // `{ to, say }`: told when the run takes the case
pub enum Pattern { Any, Choice(String), Other, Value(Value), Tuple(Vec<Pattern>) }
pub enum MatchOn { One(ValueExpr), Tuple(Vec<ValueExpr>) }
pub enum Wait { All, First, Steps(Vec<StepId>) }
pub enum OnError { Fail, Skip, Goto(StepId) }
pub struct SayHook { pub to: String, pub message: TemplateRef, pub metadata: Option<ValueExpr> }
pub struct PersonTool { pub who: Option<String> }   // `ask.<person>` / `say.<person>`; None: the model names who
pub struct Check { pub value: ExprRef, pub ty: Ty, pub cond: Option<ExprRef>, pub rule: String }

/// A value position: literal JSON, a CEL expression, a template, or a structure of them.
pub enum ValueExpr { Literal { value: Value }, Expr(ExprRef), Template(TemplateRef),
    Object { fields: IndexMap<String, ValueExpr> }, Array { items: Vec<ValueExpr> } }
pub struct ExprRef { pub id: ExprId, pub src: String, pub ty: Ty, pub asks: Vec<(String, AskId)> }
pub struct TemplateRef { pub id: TemplateId, pub src: String, pub file: Option<String> /* prompts folder */ }

pub struct PersonDecl { pub name: String, pub channel: Channel, pub implicit: bool }
pub struct Channel {                             // ask.<name>: {} | pause | cli | { <kind>: <config> }
    pub kind: String,                            // "app", "pause", "cli", "http" (built in), plugins
    pub config_src: Value,                       // as written (digest)
    #[serde(skip)] pub config: Value,            // $env resolved
}
pub struct AskDecl {
    pub id: AskId, pub site: AskSite,            // Step | Inline | Confirm { tool } | Ready | Tool (`<step>.ask`)
    pub people: Vec<String>, pub need: Need,     // several people: Any | All answers needed
    pub question: TemplateRef,                   // a person missing from `questions` gets this one
    pub questions: IndexMap<String, TemplateRef>,   // `ask: { person: question }`, in file order
    pub choices: ChoiceSource,                   // Type { name } | YesNo | Expr { expr } | Text
    pub pick: Pick, pub min: u32, pub max: Option<u32>, pub allow_other: bool,
    pub timeout: Option<Dur>, pub default: Option<Value>,
    pub choice_ty: Ty, pub answer_ty: Ty, pub result_ty: Ty,
}

pub struct ToolDecl {
    pub name: String, pub description: Option<String>, pub input: Option<Ty>,  // None: from the app
    pub runner: ToolRunner,                      // App ({}) | Command | Http | Mcp
    pub config_src: Value, #[serde(skip)] pub config: Value,
    pub timeout: Option<Dur>, pub retries: u32, pub confirm: Option<AskId>,
}
pub struct GatewayDecl { pub name: String, pub kind: GatewayKind /* Openrouter | Anthropic | Openai
    | Cloudflare | Custom */, pub config_src: Map<String, Value>, pub config: Map<String, Value> }
pub struct ModelDecl { pub name: String, pub model: String, pub gateway: String,
    pub params: Map<String, Value>, pub timeout: Dur, pub retries: u32, pub fallback: Vec<String> }
pub struct Limits { pub max_steps: u32, pub max_runs: u32, pub timeout: Dur, pub step_timeout: Dur,
    pub wait_timeout: Dur, pub on_limit: OnLimit }        // 100, 5, 10m, 60s, 30d, fail
pub struct CheckpointConfig { pub store: StoreKind, pub path: Option<String>, pub keep: Option<Dur> }
```

The program is pure data and `Serialize`; the digest is SHA-256 of its canonical JSON with
`span`s and `digest` excluded, so whitespace and comments do not change it.

## 4. Expressions (`agenz-expr`)

```rust
pub struct TypeEnv<'a> {
    pub types: &'a TypeTable,
    pub state: &'a IndexMap<String, Ty>,          // field value types
    pub steps: &'a IndexSet<String>,              // for $run.runs.<step>
    pub locals: IndexMap<String, Ty>,             // ask results (__ask0…)
    pub narrowed: IndexMap<String, String>,       // field path -> variant (match-case scope)
}
pub struct Compiler { /* accumulates */ }
impl Compiler {
    pub fn expr(&mut self, src: &str, env: &TypeEnv) -> Result<(ExprId, Ty), Vec<ExprDiag>>;
    pub fn template(&mut self, src: &str, env: &TypeEnv) -> Result<TemplateId, Vec<ExprDiag>>;
    pub fn finish(self) -> Compiled;
}
pub fn extract_asks(src: &str, first: usize) -> Result<(String, Vec<AskCall>), ExprDiag>;  // ask.<who>(...) -> __askN

pub struct Compiled { /* checked ASTs + minijinja Environment<'static> */ }
impl Compiled {
    pub fn eval(&self, id: ExprId, scope: &dyn Scope) -> Result<Value, EvalError>;
    pub fn render(&self, id: TemplateId, scope: &dyn Scope) -> Result<String, EvalError>;
}
pub trait Scope {
    fn field(&self, name: &str) -> Option<Cow<'_, Value>>;  // None = unset (reads as empty)
    fn input(&self) -> &Value;                      // $input: text
    fn context(&self) -> &Value;                    // $context
    fn run_id(&self) -> String; fn steps(&self) -> u32;
    fn runs(&self, step: &str) -> u32; fn all_runs(&self) -> Map<String, Value>;
    fn env(&self, name: &str) -> Option<String>;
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
    pub ask_id: AskId,
    pub key: String,                              // what resume answers it by: the step name, the inline
                                                  // ask's path, "<step>.confirm", "<step>.ask.<n>" (an ask
                                                  // tool's call); "<key>@<person>" when several are asked
    pub run_id: RunId, pub step: StepId, pub to: String /* a person, or "user" */,
    pub kind: AskKind,                            // Ask | Confirm { tool, input }
    pub question: String, pub choices: Vec<Choice>, pub pick: Pick,
    pub min: u32, pub max: Option<u32>, pub allow_other: bool,
    pub answer_schema: Value,                     // JSON Schema of a valid answer
    pub deadline_ms: Option<u64>,                 // unix ms
}
pub struct Choice { pub value: Value, pub label: String, pub description: Option<String>,
    pub form: Option<Value> }                     // JSON Schema of the fields a choice carries
// Answers: pick one -> the choice, `{"<choice>": {fields}}` or `{"other": text}`;
// pick many -> `{"picked": [...], "other": text}`; yes/no -> a boolean.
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
    pub output: Option<Value>,                    // the last step's result
    pub partial: Option<Value>,                   // the current result, when stopped by a limit
    pub pending: Vec<AskRequest>, pub error: Option<RunError>, pub meta: RunMeta }
pub struct RunMeta { pub steps: u32, pub runs: IndexMap<String, u32>, pub active_time_ms: u64,
    pub usage: Usage, pub stopped_by: Option<String> }
pub struct RunInput { pub input: String, pub context: Map<String, Value> }   // From<&str>, From<String>
pub struct RunError { pub kind: ErrorKind, pub message: String, pub step: Option<StepId> }

pub struct Checkpoint {
    pub schema_version: u32,                      // 1
    pub agent: AgentRef,                          // name, version, digest
    pub run_id: RunId, pub version: u64,          // CAS counter
    pub status: RunStatus,
    pub input: String, pub context: Map<String, Value>,
    pub state: IndexMap<String, Value>,           // set fields only
    pub threads: Vec<Thread>,                     // every unfinished line of execution; main (0) first
    pub runs: IndexMap<String, u32>, pub steps_executed: u32,
    pub active_time_ms: u64, pub started_at_ms: u64, pub updated_at_ms: u64,
    pub pending: Vec<AskRequest>, pub answers: IndexMap<String, Value>,
    pub usage: Usage, pub ask_deadlines: IndexMap<String, u64>,
    pub result: Option<RunResult>,
}
pub struct Thread { pub id: u32, pub status: ThreadStatus /* Running | Waiting | Paused | Delivered
    | Failed */, pub at: Option<StepId>, pub last: Option<Value>, pub branch: Option<Branch>,
    pub progress: Option<Value> /* engine-owned: a step's work so far */, pub error: Option<RunError>,
    pub stopped_by: Option<String> }
pub struct Branch { pub parent: u32, pub fork: StepId, pub start: StepId, pub group: u32,
    pub index: u32, pub join: StepId, pub state: IndexMap<String, Value>, pub writes: Vec<Write>,
    pub may_write: Vec<String>, pub detached: bool }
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
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError>;
    async fn ask_person(&self, person: &PersonDecl, req: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;
    async fn custom_llm(&self, gateway: &str, req: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError>;
}
pub enum HumanReply { Answer(Value), Defer }

/// How questions reach people of one channel kind; `http` is built in (agenz-tools).
#[async_trait]
pub trait HumanChannel: Send + Sync {
    fn kind(&self) -> &str;                                               // e.g. "slack"
    fn check(&self, person: &PersonDecl) -> Result<(), String> { Ok(()) }  // at build
    async fn ask(&self, person: &PersonDecl, req: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;
}
// Binding plugins (Python, Node) are wrapped in a HumanChannel by their binding; they get
// PersonDecl::plugin_view() = {"name", "channel", "config"} (config resolved).
pub struct StateView { pub state: Map<String, Value>, pub input: String,
    pub context: Map<String, Value>, pub run_id: Option<RunId> }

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

As built. A `GatewayDecl` or `ToolDecl` keeps `config_src` (as written, covered by the
digest) apart from `config` (`$env` resolved, never serialized).

```rust
// agenz-engine
pub struct Engine;                                   // cheap Clone (Arc<Inner>)
pub struct EngineOptions {
    pub persist_every_step: bool,                    // facade: on unless the store is memory
    pub mocks: Option<Arc<dyn StepMocks>>,           // tests / `agenz run --mocks`
    pub env: EnvFn,                                  // $env lookups at run time
    pub clock: Arc<dyn Clock>,
    pub abandon_after: Duration,                     // grace for callbacks ignoring cancellation
}
pub trait StepMocks: Send + Sync {                   // replaces prompt and ready-made model calls
    fn reply(&self, step: &str, run: u32) -> Option<MockReply>;   // value, confidence per call, delay, calls
    fn strict(&self) -> bool { true }                // unmocked step = error
}
pub struct RunOptions { pub run_id: Option<RunId>, pub events: Option<EventSink>,
    pub cancel: Option<CancellationToken>, pub allow_upgrade: bool }
impl Engine {
    pub fn new(program: Arc<Program>, compiled: Arc<Compiled>,
               adapters: HashMap<String, Arc<dyn LlmAdapter>>,      // by gateway name
               host: Arc<dyn Host>, store: Arc<dyn CheckpointStore>, opts: EngineOptions) -> Self;
    pub async fn start(&self, input: RunInput, opts: RunOptions) -> Result<RunResult, EngineError>;
    pub fn stream(&self, input: RunInput, opts: RunOptions) -> RunStream;
    pub async fn resume(&self, run: RunId, answers: Map<String, Value>, opts: RunOptions) -> Result<RunResult, EngineError>;
    pub async fn tick(&self, run: RunId, opts: RunOptions) -> Result<RunResult, EngineError>;   // D-41
    pub async fn cancel(&self, run: RunId) -> Result<Option<RunResult>, EngineError>;
    pub async fn get(&self, run: RunId) -> Result<Option<RunResult>, EngineError>;
    pub async fn wait(&self, run: RunId, timeout: Duration, poll: Duration) -> Result<Option<RunResult>, EngineError>;
}
pub enum EngineError { UnknownRun(RunId), NotPaused { run_id, status }, InvalidAnswer { key, message },
    IncompatibleCheckpoint(String), WrongAgent(RunId, String), Store(StoreError) }

// agenz (facade)
pub struct AgentBuilder;   // from_file | from_source(src, origin); checkpoints(Checkpoints); host(Arc<dyn Host>);
                           // tool/tool_with/handler/person/llm(closure); channel(Arc<dyn HumanChannel>);
                           // answer_all(host); answer_first(host); fallback_people(host);
                           // tools_options(..); mock_file_tools(); env(EnvFn) | env_map(..); mocks(..);
                           // adapter(gateway, Arc<dyn LlmAdapter>); clock(..); skip_registration_check();
                           // lenient_env(); poll_interval(..); build()
pub struct Agent;          // cheap Clone: run/run_with(impl Into<RunInput>), stream/stream_with -> RunStream,
                           // resume/resume_with, stream_resume, cancel, get, wait, purge_expired
pub struct RunStream;      // futures::Stream<Item = EventEnvelope>; run_id(), cancel(), result().await
pub enum Checkpoints { Default, Uri(String), Store(Arc<dyn CheckpointStore>) }
pub enum AgentError { Io(String), Load(LoadErrors), Registration(RegistrationError), Config(String), Engine(EngineError) }
pub struct RegistrationError { agent, missing_tools, missing_handlers, missing_gateways, missing_people,
    missing_channels, unknown_people }
pub mod host;     // FnHost (closure table), CompositeHost (the file's tools, channels, who answers each ask)
pub mod files;    // prompt_reader(base), agent_dir(file): the prompts folder
pub mod testing;  // Mocks, StepMockTable, MockHost, TestFile, discover, run_all, run_case, matches, yaml_value
// re-exports: model, ports, gateways, stores, tools, loader, load/validate/mermaid, FILE_SCHEMA
```
