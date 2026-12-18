//! Subcommands. Each returns the process exit code.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agenz::files::{agent_dir, prompt_reader};
use agenz::model::{Caps, GatewayDecl, RunInput};
use agenz::testing::{MockHost, Mocks, Outcome, StepMockTable, discover, run_all};
use agenz::{AgentBuilder, AgentError, Checkpoints, EventEnvelope, LoadOptions, RunId, RunOptions, RunStatus};
use serde_json::{Map, Value, json};

use crate::output::{self, bold, dim, green, red, render_diagnostic, render_event, yellow};
use crate::terminal::Terminal;

/// Exit codes.
pub const OK: i32 = 0;
pub const FAILED: i32 = 1;
pub const USAGE: i32 = 2;

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn env_fn(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn caps_fn(d: &GatewayDecl, m: &str) -> Option<Caps> {
    agenz::gateways::known_caps(d.kind, m)
}

/// An agent given as a folder is its `agent.yaml`.
pub fn agent_file(path: &Path) -> PathBuf {
    if path.is_dir() { path.join(agenz::loader::AGENT_FILE) } else { path.to_path_buf() }
}

/// `agenz validate <files…> [--json]`
pub fn validate(files: &[PathBuf], json_out: bool, lenient_env: bool) -> i32 {
    let mut any_error = false;
    let mut reports = vec![];
    for f in files {
        let f = &agent_file(f);
        let name = f.display().to_string();
        let src = match read(f) {
            Ok(s) => s,
            Err(e) => {
                any_error = true;
                if json_out {
                    reports.push(json!({"file": name, "ok": false, "error": e}));
                } else {
                    eprintln!("{}: {e}", red("error"));
                }
                continue;
            }
        };
        let prompts = prompt_reader(agent_dir(f));
        let opts = LoadOptions {
            env: &env_fn,
            caps: Some(&caps_fn),
            strict_env: !lenient_env,
            origin: Some(name.clone()),
            prompts: Some(&prompts),
        };
        let diags = agenz::validate(&src, &opts);
        let errors = diags.iter().filter(|d| d.is_error()).count();
        any_error |= errors > 0;
        if json_out {
            reports.push(json!({"file": name, "ok": errors == 0, "diagnostics": diags}));
        } else {
            for d in &diags {
                eprint!("{}", render_diagnostic(&name, &src, d));
            }
            let warnings = diags.len() - errors;
            if errors == 0 {
                eprintln!(
                    "{} {name}{}",
                    green("ok"),
                    if warnings > 0 { format!(" ({warnings} warnings)") } else { String::new() }
                );
            } else {
                eprintln!("{} {name}: {errors} errors, {warnings} warnings", red("invalid"));
            }
        }
    }
    if json_out {
        let v = if reports.len() == 1 { reports.remove(0) } else { Value::Array(reports) };
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    }
    if any_error { FAILED } else { OK }
}

/// `agenz graph <file>`
pub fn graph(file: &Path) -> i32 {
    match load_file(file) {
        Some(l) => {
            println!("{}", agenz::mermaid::graph(&l.program));
            OK
        }
        None => FAILED,
    }
}

/// Load an agent file for a read-only command, printing its errors.
fn load_file(file: &Path) -> Option<agenz::Loaded> {
    let file = &agent_file(file);
    let src = match read(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            return None;
        }
    };
    let prompts = prompt_reader(agent_dir(file));
    let opts = LoadOptions {
        env: &env_fn,
        caps: None,
        strict_env: false,
        origin: Some(file.display().to_string()),
        prompts: Some(&prompts),
    };
    match agenz::load(&src, &opts) {
        Ok(l) => Some(l),
        Err(e) => {
            for d in &e.diagnostics {
                eprint!("{}", render_diagnostic(&file.display().to_string(), &src, d));
            }
            None
        }
    }
}

/// `agenz explain <file> <step>`
pub fn explain(file: &Path, step: &str) -> i32 {
    let Some(l) = load_file(file) else { return FAILED };
    let p = &l.program;
    let Some(s) = p.steps.get(&agenz::model::StepId::new(step)) else {
        let names: Vec<&str> = p.steps.keys().map(|k| k.as_str()).collect();
        eprintln!("{}: no step named `{step}`{}", red("error"), agenz::loader::did_you_mean(step, &names));
        return FAILED;
    };
    print!("{}", crate::explain::step(p, s));
    OK
}

/// `agenz schema`
pub fn schema() -> i32 {
    println!("{}", agenz::FILE_SCHEMA.trim_end());
    OK
}

/// The run's `$context` from `--context k=v` pairs and `--context-json`. A value is JSON
/// when it parses as JSON, otherwise the raw text.
pub fn parse_context(pairs: &[String], json_context: Option<&str>) -> Result<Map<String, Value>, String> {
    let mut m = match json_context {
        Some(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(o)) => o,
            Ok(_) => return Err("--context-json must be a JSON object".into()),
            Err(e) => return Err(format!("--context-json: {e}")),
        },
        None => Map::new(),
    };
    for p in pairs {
        let Some((k, v)) = p.split_once('=') else {
            return Err(format!("--context `{p}`: expected key=value"));
        };
        m.insert(k.to_string(), serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_string())));
    }
    Ok(m)
}

/// Options of `agenz run`.
#[derive(Clone, Debug, Default)]
pub struct RunArgs {
    pub file: PathBuf,
    /// `$input`.
    pub text: String,
    pub context: Vec<String>,
    pub context_json: Option<String>,
    pub mocks: Option<PathBuf>,
    pub checkpoints: Option<String>,
    pub json: bool,
    pub quiet: bool,
}

fn print_load_error(file: &Path, e: &AgentError) {
    match e {
        AgentError::Load(le) => {
            let src = std::fs::read_to_string(file).unwrap_or_default();
            for d in &le.diagnostics {
                eprint!("{}", render_diagnostic(&file.display().to_string(), &src, d));
            }
        }
        other => eprintln!("{}: {other}", red("error")),
    }
}

fn event_printer(quiet: bool) -> agenz::EventSink {
    let in_tokens = Arc::new(std::sync::atomic::AtomicBool::new(false));
    Arc::new(move |e: EventEnvelope| {
        if quiet {
            return;
        }
        let Some(line) = render_event(&e) else { return };
        let mut err = std::io::stderr().lock();
        if let Some(t) = line.strip_prefix('\x00') {
            in_tokens.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = write!(err, "{t}");
        } else {
            if in_tokens.swap(false, std::sync::atomic::Ordering::Relaxed) {
                let _ = writeln!(err);
            }
            let _ = writeln!(err, "{line}");
        }
        let _ = err.flush();
    })
}

fn build_cli_agent(file: &Path, mocks: Option<&Path>, checkpoints: Option<&str>) -> Result<agenz::Agent, i32> {
    let mocks = match mocks {
        Some(p) => match read(p).and_then(|s| Mocks::parse(&s)) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{}: {}: {e}", red("error"), p.display());
                return Err(USAGE);
            }
        },
        None => Mocks::default(),
    };
    let mocks = Arc::new(mocks);
    // `{}` tools and handlers come from the mocks; the file's own tools run. Asks:
    // mocked answers first, then the person's channel, then the terminal.
    let mut b = AgentBuilder::from_file(file)
        .host(Arc::new(MockHost::new(mocks.clone())))
        .answer_first(Arc::new(MockHost::new(mocks.clone())))
        .fallback_people(Arc::new(Terminal))
        .mocks(Arc::new(StepMockTable::new(mocks, false)));
    if let Some(c) = checkpoints {
        b = b.checkpoints(Checkpoints::Uri(c.to_string()));
    }
    b.build().map_err(|e| {
        print_load_error(file, &e);
        if let AgentError::Registration(_) = e {
            eprintln!("{}", dim("hint: the CLI has no app code; mock `{}` tools and handlers with --mocks <file> (the `mock:` block of a test file)"));
        }
        FAILED
    })
}

fn finish(r: &agenz::RunResult, json_out: bool) -> i32 {
    if json_out {
        println!("{}", output::result_json(r));
    } else {
        match r.status {
            RunStatus::Completed => match &r.output {
                // Text prints as text; anything else as JSON.
                Some(Value::String(t)) => println!("{t}"),
                other => println!("{}", serde_json::to_string_pretty(other).unwrap_or_default()),
            },
            RunStatus::Paused => {
                eprintln!("{} run {} is waiting for:", yellow("paused:"), r.run_id);
                for p in &r.pending {
                    eprintln!("  {} — {}", bold(&p.key), p.question);
                }
                eprintln!(
                    "{}",
                    dim(&format!("resume with: agenz resume {} --agent <file> --answer <key>=<answer>", r.run_id))
                );
            }
            RunStatus::Failed => {
                if let Some(e) = &r.error {
                    let at = e.step.as_ref().map(|s| format!(" in step `{s}`")).unwrap_or_default();
                    eprintln!("{} {:?}{at}: {}", red("failed:"), e.kind, e.message);
                }
            }
            RunStatus::Stopped => {
                eprintln!("{} {}", yellow("stopped:"), r.meta.stopped_by.as_deref().unwrap_or("?"));
                println!("{}", serde_json::to_string_pretty(&r.partial).unwrap_or_default());
            }
            RunStatus::Running => {}
        }
    }
    match r.status {
        RunStatus::Completed | RunStatus::Paused => OK,
        _ => FAILED,
    }
}

async fn ctrl_c_cancels(token: agenz::CancellationToken) {
    if tokio::signal::ctrl_c().await.is_ok() {
        eprintln!("\n{}", yellow("cancelling…"));
        token.cancel();
    }
}

/// `agenz run <file> "<text>" [--context k=v …]`
pub async fn run(a: RunArgs) -> i32 {
    let file = agent_file(&a.file);
    let context = match parse_context(&a.context, a.context_json.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            return USAGE;
        }
    };
    let agent = match build_cli_agent(&file, a.mocks.as_deref(), a.checkpoints.as_deref()) {
        Ok(x) => x,
        Err(code) => return code,
    };
    if !a.quiet && !a.json {
        let src = std::fs::read_to_string(&file).unwrap_or_default();
        for w in agent.warnings() {
            eprint!("{}", render_diagnostic(&file.display().to_string(), &src, w));
        }
    }
    let input = RunInput::new(a.text).with_context(context);
    let token = agenz::CancellationToken::new();
    tokio::spawn(ctrl_c_cancels(token.clone()));
    let opts = RunOptions { events: Some(event_printer(a.quiet || a.json)), cancel: Some(token), ..Default::default() };
    match agent.run_with(input, opts).await {
        Ok(r) => finish(&r, a.json),
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            FAILED
        }
    }
}

/// `agenz resume <run_id> --agent <file> --answer key=json …`
pub async fn resume(
    run_id: &str,
    file: &Path,
    answers: &[String],
    mocks: Option<&Path>,
    checkpoints: Option<&str>,
    json_out: bool,
) -> i32 {
    let run_id: RunId = match run_id.parse() {
        Ok(r) => r,
        Err(_) => {
            eprintln!("{}: `{run_id}` is not a run id", red("error"));
            return USAGE;
        }
    };
    let file = &agent_file(file);
    let agent = match build_cli_agent(file, mocks, checkpoints) {
        Ok(x) => x,
        Err(code) => return code,
    };
    if checkpoints.is_none()
        && agent.program().checkpoints.as_ref().is_none_or(|c| c.store == agenz::model::StoreKind::Memory)
    {
        eprintln!(
            "{}: this agent keeps checkpoints in memory, so its paused runs are gone; run and resume it with --checkpoints sqlite",
            red("error")
        );
        return USAGE;
    }
    let mut m = Map::new();
    for a in answers {
        let Some((k, v)) = a.split_once('=') else {
            eprintln!("{}: --answer `{a}`: expected <key>=<answer>", red("error"));
            return USAGE;
        };
        m.insert(k.to_string(), serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_string())));
    }
    let opts = RunOptions { events: Some(event_printer(json_out)), ..Default::default() };
    match agent.resume_with(run_id, m, opts).await {
        Ok(r) => finish(&r, json_out),
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            FAILED
        }
    }
}

/// `agenz test <paths…>`
pub async fn test(paths: &[PathBuf], jobs: usize, json_out: bool, filter: Option<&str>) -> i32 {
    let mut cases = match discover(paths) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            return USAGE;
        }
    };
    if let Some(f) = filter {
        cases.retain(|c| c.path().display().to_string().contains(f));
    }
    if cases.is_empty() {
        eprintln!("{}: no tests found (looking for *.test.yaml and invalid fixtures)", red("error"));
        return USAGE;
    }
    let started = std::time::Instant::now();
    let reports = run_all(cases, jobs).await;
    let failed = reports.iter().filter(|r| r.outcome == Outcome::Failed).count();
    let skipped = reports.iter().filter(|r| r.outcome == Outcome::Skipped).count();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&reports).unwrap_or_default());
    } else {
        for r in &reports {
            match r.outcome {
                Outcome::Passed => eprintln!("{} {}", green("ok  "), r.name),
                Outcome::Skipped => eprintln!("{} {} {}", yellow("skip"), r.name, dim(&r.failures.join("; "))),
                Outcome::Failed => {
                    eprintln!("{} {} {}", red("FAIL"), r.name, dim(&format!("({})", r.file)));
                    for f in &r.failures {
                        eprintln!("       {}", f.replace('\n', "\n       "));
                    }
                }
            }
        }
        let passed = reports.len() - failed - skipped;
        let summary = format!(
            "{} tests: {passed} passed, {failed} failed, {skipped} skipped in {:.2}s",
            reports.len(),
            started.elapsed().as_secs_f64()
        );
        eprintln!("\n{}", if failed > 0 { red(&summary) } else { green(&summary) });
    }
    if failed > 0 { FAILED } else { OK }
}

/// `agenz codegen <file> --lang py|ts`
pub fn codegen(file: &Path, lang: &str, out: Option<&Path>) -> i32 {
    let file = &agent_file(file);
    let src = match read(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            return FAILED;
        }
    };
    let prompts = prompt_reader(agent_dir(file));
    let opts = LoadOptions {
        env: &env_fn,
        caps: None,
        strict_env: false,
        origin: Some(file.display().to_string()),
        prompts: Some(&prompts),
    };
    let program = match agenz::load(&src, &opts) {
        Ok(l) => l.program,
        Err(e) => {
            for d in &e.diagnostics {
                eprint!("{}", render_diagnostic(&file.display().to_string(), &src, d));
            }
            return FAILED;
        }
    };
    let file_name = file.file_name().and_then(|s| s.to_str()).unwrap_or(agenz::loader::AGENT_FILE);
    let code = match lang {
        "py" | "python" => crate::codegen::python::generate(&program, file_name),
        "ts" | "typescript" => crate::codegen::typescript::generate(&program, file_name),
        other => {
            eprintln!("{}: unknown language `{other}` (py or ts)", red("error"));
            return USAGE;
        }
    };
    match out {
        Some(p) => match std::fs::write(p, code) {
            Ok(()) => {
                eprintln!("{} {}", green("wrote"), p.display());
                OK
            }
            Err(e) => {
                eprintln!("{}: cannot write {}: {e}", red("error"), p.display());
                FAILED
            }
        },
        None => {
            print!("{code}");
            OK
        }
    }
}

/// What `agenz init` writes: the Level 1 agent, every optional field commented out.
pub const INIT_TEMPLATE: &str = include_str!("init.agent.yaml");

/// `agenz init <name>`: write `<name>.agent.yaml`, or `<dir>/<name>.agent.yaml`.
pub fn init(name: &str, dir: &Path) -> i32 {
    let valid = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.starts_with(|c: char| c.is_ascii_lowercase());
    if !valid {
        eprintln!("{}: `{name}` is not an agent name: use lowercase letters, digits and dashes", red("error"));
        return USAGE;
    }
    let path = dir.join(format!("{name}{}", agenz::loader::AGENT_SUFFIX));
    if path.exists() {
        eprintln!("{}: {} already exists", red("error"), path.display());
        return FAILED;
    }
    let text = INIT_TEMPLATE.replacen("name: hello", &format!("name: {name}"), 1);
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, text)) {
        eprintln!("{}: cannot write {}: {e}", red("error"), path.display());
        return FAILED;
    }
    eprintln!("{} {}", green("wrote"), path.display());
    eprintln!("{}", dim(&format!("try it: agenz run {} \"hello\"", path.display())));
    OK
}

/// `agenz migrate <files…>`: rewrite files written for an older format. There is one
/// format so far: a file that loads is up to date, and one that does not is reported.
pub fn migrate(files: &[PathBuf]) -> i32 {
    let mut code = OK;
    for f in files {
        let f = &agent_file(f);
        let name = f.display().to_string();
        let src = match read(f) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: {e}", red("error"));
                code = FAILED;
                continue;
            }
        };
        let prompts = prompt_reader(agent_dir(f));
        let opts = LoadOptions {
            env: &env_fn,
            caps: None,
            strict_env: false,
            origin: Some(name.clone()),
            prompts: Some(&prompts),
        };
        match agenz::load(&src, &opts) {
            Ok(_) => eprintln!("{} {name}: already in the current format", green("ok")),
            Err(e) => {
                for d in &e.diagnostics {
                    eprint!("{}", render_diagnostic(&name, &src, d));
                }
                eprintln!(
                    "{} {name}: does not load; there is no older format to convert it from, so fix the errors above",
                    red("invalid")
                );
                code = FAILED;
            }
        }
    }
    code
}

/// Environment variables as a map (for tests).
pub fn env_map() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// `agenz serve --config <file>`: serve until Ctrl-C or SIGTERM, then shut down
/// gracefully (running steps get `shutdown_grace`).
pub async fn serve(config: &Path) -> i32 {
    match agenz_server::run_from_config_file(config).await {
        Ok(()) => OK,
        Err(e) => {
            eprintln!("{}: {e}", red("error"));
            FAILED
        }
    }
}
