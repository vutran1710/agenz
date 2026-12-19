//! The test runner behind `agenz test` and the binding conformance runners
//! (format: docs/design/06-test-format.md).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz_engine::{MockReply, RunOptions, StepMocks};
use agenz_loader::LoadOptions;
use agenz_model::json::{compact, json_eq};
use agenz_model::{
    AskRequest, Caps, ChatRequest, ChatResponse, DiagCode, Dur, Event, EventEnvelope, GatewayDecl, GatewayError,
    HostError, Level, PersonDecl, RunId, RunInput, RunResult, Value,
};
use agenz_ports::{Cx, Host, HumanReply, Registry, StateView, ToolSignature, async_trait};
use agenz_stores::MemoryStore;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Map;

use crate::agent::{AgentBuilder, AgentError, Checkpoints};

/// A tool call a mocked model makes before answering (`mock.calls`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockCall {
    pub tool: String,
    #[serde(default)]
    pub input: Value,
}

/// `mock.calls` of one prompt step: the calls of its first round, or one list per
/// round.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum MockCalls {
    Rounds(Vec<Vec<MockCall>>),
    One(Vec<MockCall>),
}

impl MockCalls {
    /// The calls of each round, as `(tool, input)`.
    pub fn rounds(&self) -> Vec<Vec<(String, Value)>> {
        let one = |c: &[MockCall]| c.iter().map(|c| (c.tool.clone(), c.input.clone())).collect();
        match self {
            MockCalls::Rounds(r) => r.iter().map(|c| one(c)).collect(),
            MockCalls::One(c) => vec![one(c)],
        }
    }
}

/// `mock.confidence` of one model step (classify, any other ready-made step, a prompt):
/// how sure the model is of its mocked answer. One value, or a list read one per run of
/// the step (the last repeats), like `sequences`.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Confidence {
    One(f64),
    PerRun(Vec<f64>),
}

impl Confidence {
    /// The confidence of the step's `run`-th run (1-based).
    fn at(&self, run: u32) -> Option<f64> {
        match self {
            Confidence::One(c) => Some(*c),
            Confidence::PerRun(v) => v.get(run.max(1) as usize - 1).or(v.last()).copied(),
        }
    }
}

/// The `mock:` block of a test file (also the `--mocks` file of `agenz run`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mocks {
    /// Step -> the model's answer.
    #[serde(default)]
    pub steps: IndexMap<String, Value>,
    /// Step -> answers for its successive runs (the last repeats).
    #[serde(default)]
    pub sequences: IndexMap<String, Vec<Value>>,
    /// Model step -> the model's rating of its mocked answer: one value, or one per
    /// model call in the step run (the last repeats). Unset: 1.
    #[serde(default)]
    pub confidence: IndexMap<String, Confidence>,
    /// Prompt step -> tool calls the model makes before answering: one round, or a
    /// list of rounds.
    #[serde(default)]
    pub calls: IndexMap<String, MockCalls>,
    #[serde(default)]
    pub tools: IndexMap<String, Value>,
    #[serde(default)]
    pub tool_sequences: IndexMap<String, Vec<Value>>,
    #[serde(default)]
    pub tool_errors: IndexMap<String, String>,
    #[serde(default)]
    pub handlers: IndexMap<String, Value>,
    #[serde(default)]
    pub delays: IndexMap<String, String>,
    /// Ask key -> answer; an ask whose key is not listed pauses the run.
    #[serde(default)]
    pub people: IndexMap<String, Value>,
}

impl Mocks {
    /// Parse a mocks document (YAML or JSON).
    pub fn parse(src: &str) -> Result<Mocks, String> {
        let v = yaml_value(src)?;
        let v = match v {
            Value::Object(mut o) if o.contains_key("mock") && o.len() == 1 => o.remove("mock").unwrap_or_default(),
            other => other,
        };
        let m: Mocks = serde_json::from_value(v).map_err(|e| format!("invalid mocks: {e}"))?;
        m.check()?;
        Ok(m)
    }

    fn check(&self) -> Result<(), String> {
        for (k, d) in &self.delays {
            Dur::parse(d).map_err(|e| format!("mock.delays.{k}: {e}"))?;
        }
        for (k, v) in &self.sequences {
            if v.is_empty() {
                return Err(format!("mock.sequences.{k} is empty"));
            }
        }
        for (k, v) in &self.tool_sequences {
            if v.is_empty() {
                return Err(format!("mock.tool_sequences.{k} is empty"));
            }
        }
        Ok(())
    }

    fn delay(&self, name: &str) -> Option<Duration> {
        self.delays.get(name).and_then(|d| Dur::parse(d).ok()).map(|d| d.duration())
    }
}

/// Replaces model calls of `prompt` and `classify` steps.
pub struct StepMockTable {
    mocks: Arc<Mocks>,
    strict: bool,
}

impl StepMockTable {
    pub fn new(mocks: Arc<Mocks>, strict: bool) -> Self {
        StepMockTable { mocks, strict }
    }
}

impl StepMocks for StepMockTable {
    fn reply(&self, step: &str, run: u32) -> Option<MockReply> {
        let m = &self.mocks;
        let value = match m.sequences.get(step) {
            Some(seq) => seq.get((run.max(1) as usize - 1).min(seq.len() - 1)).cloned(),
            None => m.steps.get(step).cloned(),
        }?;
        Some(MockReply {
            value: Ok(value),
            confidence: m.confidence.get(step).and_then(|c| c.at(run)).into_iter().collect(),
            delay: m.delay(step),
            calls: m.calls.get(step).map(MockCalls::rounds).unwrap_or_default(),
        })
    }
    fn strict(&self) -> bool {
        self.strict
    }
}

/// A [`Host`] answering from a [`Mocks`] table. Every ask, whoever it asks, is answered
/// from `people` (by ask key, or bare ask id); otherwise it defers.
pub struct MockHost {
    mocks: Arc<Mocks>,
    calls: Mutex<HashMap<String, usize>>,
}

impl MockHost {
    pub fn new(mocks: Arc<Mocks>) -> Self {
        MockHost { mocks, calls: Mutex::new(HashMap::new()) }
    }
}

#[async_trait]
impl Host for MockHost {
    fn registry(&self) -> Registry {
        let m = &self.mocks;
        let mut tools: Vec<String> =
            m.tools.keys().chain(m.tool_sequences.keys()).chain(m.tool_errors.keys()).cloned().collect();
        tools.sort();
        tools.dedup();
        Registry {
            tools: tools.into_iter().map(|name| ToolSignature { name, ..Default::default() }).collect(),
            handlers: m.handlers.keys().cloned().collect(),
            // Mocked answers are installed with `answer_all`, not as a person.
            people: vec![],
            adapters: vec![],
        }
    }

    async fn call_tool(&self, name: &str, _input: Value, cx: &Cx) -> Result<Value, HostError> {
        let m = &self.mocks;
        if let Some(d) = m.delay(name) {
            tokio::select! {
                _ = tokio::time::sleep(d) => {}
                _ = cx.cancel.cancelled() => return Err(HostError::Cancelled),
            }
        }
        if let Some(e) = m.tool_errors.get(name) {
            return Err(HostError::failed(e.clone()));
        }
        if let Some(seq) = m.tool_sequences.get(name) {
            let n = {
                let mut c = self.calls.lock().expect("calls");
                let n = c.entry(name.to_string()).or_insert(0);
                *n += 1;
                *n
            };
            return Ok(seq[(n - 1).min(seq.len() - 1)].clone());
        }
        match m.tools.get(name) {
            Some(v) => Ok(v.clone()),
            None => Err(HostError::NotRegistered { what: "tool".into(), name: name.into() }),
        }
    }

    async fn run_handler(&self, name: &str, _input: Value, _state: StateView, cx: &Cx) -> Result<Value, HostError> {
        if let Some(d) = self.mocks.delay(name) {
            tokio::select! {
                _ = tokio::time::sleep(d) => {}
                _ = cx.cancel.cancelled() => return Err(HostError::Cancelled),
            }
        }
        match self.mocks.handlers.get(name) {
            Some(v) => Ok(v.clone()),
            None => Err(HostError::NotRegistered { what: "handler".into(), name: name.into() }),
        }
    }

    async fn ask_person(&self, _person: &PersonDecl, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        let a = &self.mocks.people;
        if let Some(v) = a.get(&request.key).or_else(|| a.get(request.ask_id.as_str())) {
            return Ok(HumanReply::Answer(v.clone()));
        }
        Ok(HumanReply::Defer)
    }

    async fn custom_llm(&self, gateway: &str, _request: ChatRequest, _cx: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom gateway `{gateway}` is not mocked")))
    }
}

/// YAML (or JSON) text to JSON.
pub fn yaml_value(src: &str) -> Result<Value, String> {
    agenz_loader::yaml::parse(src).map(|n| n.to_json()).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTest {
    agent: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    context: Map<String, Value>,
    #[serde(default)]
    live: bool,
    #[serde(default)]
    env: IndexMap<String, Value>,
    #[serde(default)]
    mock: Option<Mocks>,
    #[serde(default)]
    expect: Map<String, Value>,
    #[serde(default)]
    then: Vec<RawPhase>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPhase {
    #[serde(default)]
    people: Map<String, Value>,
    #[serde(default)]
    expect: Map<String, Value>,
}

/// A parsed test file.
#[derive(Clone, Debug)]
pub struct TestFile {
    pub path: PathBuf,
    pub agent: PathBuf,
    pub name: String,
    /// `$input`.
    pub input: String,
    /// `$context`.
    pub context: Map<String, Value>,
    pub live: bool,
    pub env: IndexMap<String, String>,
    pub mocks: Mocks,
    pub expect: Map<String, Value>,
    /// Resume phases: the answers by ask key, and what to expect after.
    pub then: Vec<(Map<String, Value>, Map<String, Value>)>,
}

const EXPECT_KEYS: &[&str] = &[
    "status",
    "ran",
    "not_ran",
    "runs",
    "steps",
    "stopped_by",
    "meta",
    "output",
    "partial",
    "state",
    "pending",
    "error",
    "events",
    "said",
];

impl TestFile {
    pub fn load(path: &Path) -> Result<TestFile, String> {
        let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let v = yaml_value(&src)?;
        let raw: RawTest = serde_json::from_value(v).map_err(|e| format!("invalid test file: {e}"))?;
        let dir = path.parent().unwrap_or(Path::new("."));
        let mocks = raw.mock.unwrap_or_default();
        mocks.check()?;
        for (k, _) in raw.expect.iter().chain(raw.then.iter().flat_map(|p| p.expect.iter())) {
            if !EXPECT_KEYS.contains(&k.as_str()) {
                return Err(format!("unknown expectation `{k}` (expected one of {})", EXPECT_KEYS.join(", ")));
            }
        }
        let stem = path.file_name().and_then(|s| s.to_str()).unwrap_or("test");
        let stem = stem.strip_suffix(TEST_SUFFIX).or_else(|| stem.strip_suffix(".yaml")).unwrap_or(stem);
        // A folder means its `agent.yaml`.
        let mut agent = dir.join(&raw.agent);
        if agent.is_dir() {
            agent = agent.join(agenz_loader::AGENT_FILE);
        }
        Ok(TestFile {
            path: path.to_path_buf(),
            agent,
            name: raw.name.unwrap_or_else(|| stem.to_string()),
            input: match raw.input {
                Value::Null => String::new(),
                Value::String(s) => s,
                other => compact(&other),
            },
            context: raw.context,
            live: raw.live,
            env: raw
                .env
                .into_iter()
                .map(|(k, v)| {
                    let s = match v {
                        Value::String(s) => s,
                        other => compact(&other),
                    };
                    (k, s)
                })
                .collect(),
            mocks,
            expect: raw.expect,
            then: raw.then.into_iter().map(|p| (p.people, p.expect)).collect(),
        })
    }
}

/// Outcome of one test.
#[derive(Clone, Debug, serde::Serialize)]
pub struct TestReport {
    pub name: String,
    pub file: String,
    pub outcome: Outcome,
    /// Why it failed (empty when it passed).
    pub failures: Vec<String>,
    pub duration_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    Skipped,
}

impl TestReport {
    pub fn passed(&self) -> bool {
        self.outcome != Outcome::Failed
    }
}

/// The suffix of test files.
pub const TEST_SUFFIX: &str = ".test.yaml";

/// One thing to test.
#[derive(Clone, Debug)]
pub enum TestCase {
    /// A `*.test.yaml` file.
    Run(PathBuf),
    /// An agent file that starts with `# expect:` lines and must fail to load (or warn).
    Invalid(PathBuf),
}

impl TestCase {
    pub fn path(&self) -> &Path {
        match self {
            TestCase::Run(p) | TestCase::Invalid(p) => p,
        }
    }
}

fn has_expect_header(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|s| {
            s.lines()
                .take_while(|l| l.trim_start().starts_with('#') || l.trim().is_empty())
                .any(|l| l.trim_start().trim_start_matches('#').trim_start().starts_with("expect:"))
        })
        .unwrap_or(false)
}

/// Find test cases under the given files and directories.
pub fn discover(paths: &[PathBuf]) -> Result<Vec<TestCase>, String> {
    let mut out = vec![];
    for p in paths {
        if p.is_dir() {
            let mut files = vec![];
            walk(p, &mut files).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            files.sort();
            for f in files {
                let name = f.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.ends_with(TEST_SUFFIX) {
                    out.push(TestCase::Run(f));
                } else if agenz_loader::is_agent_file(name) && has_expect_header(&f) {
                    out.push(TestCase::Invalid(f));
                }
            }
        } else if p.exists() {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if agenz_loader::is_agent_file(name) && has_expect_header(p) {
                out.push(TestCase::Invalid(p.clone()));
            } else {
                out.push(TestCase::Run(p.clone()));
            }
        } else {
            return Err(format!("{} does not exist", p.display()));
        }
    }
    Ok(out)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}

/// Run test cases concurrently (at most `jobs` at a time). Reports keep input order.
pub async fn run_all(cases: Vec<TestCase>, jobs: usize) -> Vec<TestReport> {
    let sem = Arc::new(tokio::sync::Semaphore::new(jobs.max(1)));
    let mut handles = vec![];
    for c in cases {
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _p = sem.acquire_owned().await;
            run_case(&c).await
        }));
    }
    let mut out = vec![];
    for h in handles {
        match h.await {
            Ok(r) => out.push(r),
            Err(e) => out.push(TestReport {
                name: "?".into(),
                file: String::new(),
                outcome: Outcome::Failed,
                failures: vec![format!("test task panicked: {e}")],
                duration_ms: 0,
            }),
        }
    }
    out
}

pub async fn run_case(c: &TestCase) -> TestReport {
    match c {
        TestCase::Run(p) => run_test_file(p).await,
        TestCase::Invalid(p) => run_invalid(p),
    }
}

pub async fn run_test_file(path: &Path) -> TestReport {
    let started = Instant::now();
    let file = path.display().to_string();
    let tf = match TestFile::load(path) {
        Ok(t) => t,
        Err(e) => {
            return TestReport {
                name: file_stem(path),
                file,
                outcome: Outcome::Failed,
                failures: vec![e],
                duration_ms: 0,
            };
        }
    };
    let name = tf.name.clone();
    let failures = run_test_timed(tf).await;
    TestReport {
        name,
        file,
        outcome: if failures.is_empty() { Outcome::Passed } else { Outcome::Failed },
        failures,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn file_stem(p: &Path) -> String {
    p.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string()
}

/// Run a test on its own runtime. Mocked tests (`live: false`) run on a paused Tokio
/// clock: mock delays and every engine deadline are virtual, so timing tests are exact
/// and fast however loaded the machine is. Time auto-advances only when every task is
/// idle (and not while a blocking call, such as sqlite, is in progress). Live tests
/// talk to real services and keep real time.
pub async fn run_test_timed(tf: TestFile) -> Vec<String> {
    if tf.live {
        return run_test(&tf).await;
    }
    let task = tokio::task::spawn_blocking(move || {
        match tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build() {
            Ok(rt) => rt.block_on(run_test(&tf)),
            Err(e) => vec![format!("cannot start the test runtime: {e}")],
        }
    });
    task.await.unwrap_or_else(|e| vec![format!("test task panicked: {e}")])
}

/// Run one test file. Returns the failures (empty when it passes).
pub async fn run_test(tf: &TestFile) -> Vec<String> {
    let mocks = Arc::new(tf.mocks.clone());
    let host = Arc::new(MockHost::new(mocks.clone()));
    let env: HashMap<String, String> = tf.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    // A mocked test sees only its `env:`; a live one also the process's, so a real key
    // can come from the shell (`OPENROUTER_API_KEY=… agenz test live/`).
    let live = tf.live;
    let env_fn: agenz_engine::EnvFn =
        Arc::new(move |k: &str| env.get(k).cloned().or_else(|| if live { std::env::var(k).ok() } else { None }));
    let agent = AgentBuilder::from_file(&tf.agent)
        .env(env_fn)
        .mocks(Arc::new(StepMockTable::new(mocks, !tf.live)))
        .host(host.clone())
        .answer_all(host)
        .mock_file_tools()
        .checkpoints(Checkpoints::Store(Arc::new(MemoryStore::new())))
        .skip_registration_check()
        // Tools, channels and gateways are never called in a test, so their config's
        // `$env.X` need not be set.
        .lenient_env()
        .build();
    let agent = match agent {
        Ok(a) => a,
        Err(AgentError::Load(e)) => return vec![format!("the agent failed to load:\n{e}")],
        Err(e) => return vec![format!("the agent could not be created: {e}")],
    };
    let events: Arc<Mutex<Vec<EventEnvelope>>> = Arc::default();
    let sink = {
        let ev = events.clone();
        Arc::new(move |e: EventEnvelope| ev.lock().expect("events").push(e))
    };
    let mut failures = vec![];
    let run_id = RunId::new();
    let opts = RunOptions { run_id: Some(run_id), events: Some(sink.clone()), ..Default::default() };
    let input = RunInput { input: tf.input.clone(), context: tf.context.clone() };
    let first = agent.run_with(input, opts).await;
    let mut all_events: Vec<EventEnvelope> = vec![];
    let mut phase_result = first;
    let phases = std::iter::once((None, &tf.expect)).chain(tf.then.iter().map(|(a, e)| (Some(a), e)));
    for (i, (answers, expect)) in phases.enumerate() {
        let label = if i == 0 { String::new() } else { format!("then[{}]: ", i - 1) };
        if let Some(answers) = answers {
            let opts = RunOptions { run_id: Some(run_id), events: Some(sink.clone()), ..Default::default() };
            phase_result = agent.resume_with(run_id, answers.clone(), opts).await;
        }
        let phase_events: Vec<EventEnvelope> = std::mem::take(&mut *events.lock().expect("events"));
        all_events.extend(phase_events.iter().cloned());
        let result = match &phase_result {
            Ok(r) => r.clone(),
            Err(e) => {
                failures.push(format!("{label}the run could not start: {e}"));
                return failures;
            }
        };
        let state = match agent.store().load(run_id).await {
            Ok(Some(cp)) => Value::Object(cp.state.into_iter().collect()),
            _ => Value::Object(Map::new()),
        };
        let obs = Observed { result: &result, phase_events: &phase_events, all_events: &all_events, state: &state };
        for f in check_expect(expect, &obs) {
            failures.push(format!("{label}{f}"));
        }
        if !failures.is_empty() {
            failures
                .push(format!("{label}run result: {}", compact(&serde_json::to_value(&result).unwrap_or_default())));
            break;
        }
    }
    failures
}

struct Observed<'a> {
    result: &'a RunResult,
    phase_events: &'a [EventEnvelope],
    all_events: &'a [EventEnvelope],
    state: &'a Value,
}

/// Steps that finished, in order.
fn finished_steps(events: &[EventEnvelope]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.event {
            agenz_model::Event::StepEnded { step, .. } => Some(step.to_string()),
            _ => None,
        })
        .collect()
}

/// Steps that started, in order.
fn started_steps(events: &[EventEnvelope]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.event {
            agenz_model::Event::StepStarted { step, .. } => Some(step.to_string()),
            _ => None,
        })
        .collect()
}

fn is_subsequence(want: &[String], have: &[String]) -> bool {
    let mut it = have.iter();
    want.iter().all(|w| it.any(|h| h == w))
}

fn strings(v: &Value) -> Option<Vec<String>> {
    v.as_array().map(|a| {
        a.iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => compact(other),
            })
            .collect()
    })
}

fn check_expect(expect: &Map<String, Value>, o: &Observed) -> Vec<String> {
    let mut f = vec![];
    let r = o.result;
    let rv = serde_json::to_value(r).unwrap_or_default();
    for (k, want) in expect {
        match k.as_str() {
            "status" => {
                let have = r.status.as_str();
                if want.as_str() != Some(have) {
                    f.push(format!("status: expected {}, got {have}", compact(want)));
                }
            }
            "ran" => {
                let have = finished_steps(o.all_events);
                match strings(want) {
                    Some(w) if is_subsequence(&w, &have) => {}
                    _ => f.push(format!("ran: expected {} in order, finished {}", compact(want), have.join(", "))),
                }
            }
            "not_ran" => {
                let have = started_steps(o.all_events);
                for s in strings(want).unwrap_or_default() {
                    if have.contains(&s) {
                        f.push(format!("not_ran: `{s}` ran"));
                    }
                }
            }
            "runs" => {
                if let Some(m) = want.as_object() {
                    for (step, n) in m {
                        let have = r.meta.runs.get(step).copied().unwrap_or(0);
                        if n.as_u64() != Some(have as u64) {
                            f.push(format!("runs.{step}: expected {n}, got {have}"));
                        }
                    }
                }
            }
            "steps" => {
                if want.as_u64() != Some(r.meta.steps as u64) {
                    f.push(format!("steps: expected {want}, got {}", r.meta.steps));
                }
            }
            "stopped_by" => {
                let have = r.meta.stopped_by.clone().map(Value::String).unwrap_or(Value::Null);
                if !json_eq(want, &have) {
                    f.push(format!("stopped_by: expected {}, got {}", compact(want), compact(&have)));
                }
            }
            "output" | "partial" => {
                let have = rv.get(k.as_str()).cloned().unwrap_or(Value::Null);
                match_partial_object(k, want, &have, &mut f);
            }
            "state" => match_partial_object("state", want, o.state, &mut f),
            "error" => {
                let have = rv.get("error").cloned().unwrap_or(Value::Null);
                match_partial_object("error", want, &have, &mut f);
            }
            "pending" => {
                let have: Vec<String> = r.pending.iter().map(|p| p.key.clone()).collect();
                let items = want.as_array().cloned().unwrap_or_default();
                if items.len() != have.len() {
                    f.push(format!("pending: expected {}, got [{}]", compact(want), have.join(", ")));
                    continue;
                }
                // An item is an ask key, or an object matched partially against the request.
                let requests = rv.get("pending").and_then(Value::as_array).cloned().unwrap_or_default();
                for (i, (w, req)) in items.iter().zip(&requests).enumerate() {
                    match w {
                        Value::String(key) if *key == have[i] => {}
                        Value::Object(_) => match_partial_object(&format!("pending[{i}]"), w, req, &mut f),
                        _ => f.push(format!("pending: expected {}, got [{}]", compact(want), have.join(", "))),
                    }
                }
            }
            "events" => {
                let have: Vec<String> = o.phase_events.iter().map(|e| e.event.type_name().to_string()).collect();
                match strings(want) {
                    Some(w) if is_subsequence(&w, &have) => {}
                    _ => f.push(format!("events: expected {} in order, got {}", compact(want), have.join(", "))),
                }
            }
            // Every message told in this phase, in order: `{ to, message, hook?, metadata? }`
            // each matched partially (`message: { contains: … }`).
            "said" => {
                let have: Vec<Value> = o
                    .phase_events
                    .iter()
                    .filter(|e| matches!(e.event, Event::Said { .. }))
                    .filter_map(|e| serde_json::to_value(&e.event).ok())
                    .collect();
                let items = want.as_array().cloned().unwrap_or_default();
                if items.len() != have.len() {
                    let got: Vec<String> = have.iter().map(compact).collect();
                    f.push(format!("said: expected {}, got [{}]", compact(want), got.join(", ")));
                    continue;
                }
                for (i, (w, h)) in items.iter().zip(&have).enumerate() {
                    match_partial_object(&format!("said[{i}]"), w, h, &mut f);
                }
            }
            // `_meta` beside each step's last result (its last `step_ended`), and beside
            // the run's output under `output`, matched partially.
            "meta" => {
                for (step, w) in want.as_object().into_iter().flatten() {
                    let have = if step == "output" {
                        r.output_meta.as_ref().map(|m| m.to_value())
                    } else {
                        o.all_events.iter().rev().find_map(|e| match &e.event {
                            Event::StepEnded { step: s, meta, .. } if s.as_str() == step => {
                                Some(meta.as_ref().map(|m| m.to_value()).unwrap_or(Value::Null))
                            }
                            _ => None,
                        })
                    };
                    match have {
                        Some(h) => match_partial_object(&format!("meta.{step}"), w, &h, &mut f),
                        None => f.push(format!("meta.{step}: expected {}, got nothing (it never ended)", compact(w))),
                    }
                }
            }
            other => f.push(format!("unknown expectation `{other}`")),
        }
    }
    f
}

/// Compare only the keys listed in `want`.
fn match_partial_object(what: &str, want: &Value, have: &Value, f: &mut Vec<String>) {
    match (want, have) {
        (Value::Object(w), Value::Object(h)) if matcher_of(want).is_none() => {
            for (k, wv) in w {
                let path = format!("{what}.{k}");
                match h.get(k) {
                    Some(hv) => {
                        if let Err(e) = matches(wv, hv) {
                            f.push(format!("{path}: {e}"));
                        }
                    }
                    None => f.push(format!("{path}: missing (expected {})", compact(wv))),
                }
            }
        }
        _ => {
            if let Err(e) = matches(want, have) {
                f.push(format!("{what}: {e}"));
            }
        }
    }
}

fn matcher_of(v: &Value) -> Option<(&str, &Value)> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let (k, a) = o.iter().next()?;
    matches!(k.as_str(), "contains" | "matches" | "size" | "any" | "equals").then_some((k.as_str(), a))
}

/// Match a value against an expectation (exact canonical comparison, or a matcher).
pub fn matches(want: &Value, have: &Value) -> Result<(), String> {
    if let Some((m, arg)) = matcher_of(want) {
        let ok = match m {
            "any" => true,
            "equals" => json_eq(arg, have),
            "contains" => match have {
                Value::String(s) => arg.as_str().is_some_and(|a| s.contains(a)),
                Value::Array(a) => a.iter().any(|x| matches(arg, x).is_ok()),
                Value::Object(o) => arg.as_str().is_some_and(|a| o.contains_key(a)),
                _ => false,
            },
            "matches" => match (have, arg.as_str()) {
                (Value::String(s), Some(re)) => match regex::Regex::new(re) {
                    Ok(r) => r.is_match(s),
                    Err(e) => return Err(format!("bad regex {re}: {e}")),
                },
                _ => false,
            },
            "size" => {
                let n = match have {
                    Value::String(s) => Some(s.chars().count()),
                    Value::Array(a) => Some(a.len()),
                    Value::Object(o) => Some(o.len()),
                    _ => None,
                };
                n.is_some_and(|n| arg.as_u64() == Some(n as u64))
            }
            _ => false,
        };
        return if ok { Ok(()) } else { Err(format!("expected {} got {}", compact(want), compact(have))) };
    }
    match (want, have) {
        (Value::Array(w), Value::Array(h)) => {
            if w.len() != h.len() {
                return Err(format!("expected {} got {}", compact(want), compact(have)));
            }
            for (i, (a, b)) in w.iter().zip(h).enumerate() {
                matches(a, b).map_err(|e| format!("[{i}]: {e}"))?;
            }
            Ok(())
        }
        (Value::Object(w), Value::Object(h)) => {
            if w.len() != h.len() || w.keys().any(|k| !h.contains_key(k)) {
                return Err(format!("expected {} got {}", compact(want), compact(have)));
            }
            for (k, a) in w {
                matches(a, &h[k]).map_err(|e| format!(".{k}: {e}"))?;
            }
            Ok(())
        }
        _ if json_eq(want, have) => Ok(()),
        _ => Err(format!("expected {} got {}", compact(want), compact(have))),
    }
}

/// Check an invalid fixture: every `# expect: Code @ path` must be reported.
pub fn run_invalid(path: &Path) -> TestReport {
    let started = Instant::now();
    let file = path.display().to_string();
    let name = file_stem(path);
    let report = |outcome, failures| TestReport {
        name: name.clone(),
        file: file.clone(),
        outcome,
        failures,
        duration_ms: started.elapsed().as_millis() as u64,
    };
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return report(Outcome::Failed, vec![format!("cannot read: {e}")]),
    };
    let mut expects: Vec<(String, Option<String>)> = vec![];
    for l in src.lines() {
        let t = l.trim();
        if !t.starts_with('#') {
            if t.is_empty() {
                continue;
            }
            break;
        }
        let body = t.trim_start_matches('#').trim();
        if let Some(reason) = body.strip_prefix("skip:") {
            return report(Outcome::Skipped, vec![reason.trim().to_string()]);
        }
        if let Some(e) = body.strip_prefix("expect:") {
            let e = e.split("  ").next().unwrap_or(e).trim();
            let e = e.split(" (").next().unwrap_or(e).trim();
            match e.split_once('@') {
                Some((c, p)) => expects.push((c.trim().to_string(), Some(p.trim().to_string()))),
                None => expects.push((e.trim().to_string(), None)),
            }
        }
    }
    let env = |k: &str| std::env::var(k).ok();
    let caps = |d: &GatewayDecl, m: &str| -> Option<Caps> { agenz_gateways::known_caps(d.kind, m) };
    let prompts = crate::files::prompt_reader(crate::files::agent_dir(Path::new(&file)));
    let opts = LoadOptions {
        env: &env,
        caps: Some(&caps),
        strict_env: true,
        origin: Some(file.clone()),
        prompts: Some(&prompts),
    };
    let diags = crate::validate(&src, &opts);
    let mut failures = vec![];
    let mut all_warnings = true;
    for (code, p) in &expects {
        let Some(dc) = DiagCode::parse(code) else {
            failures.push(format!("unknown diagnostic code `{code}`"));
            continue;
        };
        if dc.level() == Level::Error {
            all_warnings = false;
        }
        let found = diags.iter().any(|d| d.code == dc && p.as_ref().is_none_or(|p| &d.path == p));
        if !found {
            failures.push(format!(
                "expected {code}{} but validation reported: {}",
                p.as_ref().map(|p| format!(" @ {p}")).unwrap_or_default(),
                if diags.is_empty() {
                    "nothing".to_string()
                } else {
                    diags.iter().map(|d| format!("{} @ {}", d.code.as_str(), d.path)).collect::<Vec<_>>().join("; ")
                }
            ));
        }
    }
    if expects.is_empty() {
        failures.push("no `# expect:` lines".into());
    } else if all_warnings && failures.is_empty() {
        let errors: Vec<String> = diags
            .iter()
            .filter(|d| d.is_error())
            .map(|d| format!("{} @ {}: {}", d.code.as_str(), d.path, d.message))
            .collect();
        if !errors.is_empty() {
            failures.push(format!("only warnings were expected, but the agent failed to load: {}", errors.join("; ")));
        }
    }
    report(if failures.is_empty() { Outcome::Passed } else { Outcome::Failed }, failures)
}
