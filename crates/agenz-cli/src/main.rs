//! `agenz`: validate, run, draw, test, resume and serve agents.

use std::path::PathBuf;

use agenz_cli::cmd;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "agenz",
    version,
    about = "Run Agenz agents: validate, run, graph, test, resume, schema, codegen, serve"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run every validation rule; exit 1 on any error.
    Validate {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
        /// Do not fail on `$env.X` config values that are unset.
        #[arg(long)]
        lenient_env: bool,
    },
    /// Run an agent; asks are answered in the terminal. Tools and handlers come from --mocks.
    Run {
        file: PathBuf,
        /// An input value: `key=value` (JSON, or text for `string` inputs).
        #[arg(short, long = "input", value_name = "KEY=VALUE")]
        inputs: Vec<String>,
        /// All inputs as one JSON object.
        #[arg(long, value_name = "JSON")]
        input_json: Option<String>,
        /// A mocks file (the `mock:` block of a test file).
        #[arg(long)]
        mocks: Option<PathBuf>,
        /// Checkpoint store URI, e.g. sqlite:///tmp/runs.db (overrides the agent's).
        #[arg(long)]
        checkpoints: Option<String>,
        /// Print the full RunResult as JSON and no progress.
        #[arg(long)]
        json: bool,
        /// No progress output.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Print a Mermaid flowchart of the agent's steps.
    Graph { file: PathBuf },
    /// Run test files (*.agenz-test.yaml) and invalid fixtures; exit 1 on any failure.
    Test {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Tests to run at once.
        #[arg(short, long, default_value_t = 8)]
        jobs: usize,
        /// Only tests whose path contains this text.
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused run from a persistent checkpoint store.
    Resume {
        run_id: String,
        /// The agent file the run belongs to.
        #[arg(long)]
        agent: PathBuf,
        /// An answer: `<ask key>=<json>`.
        #[arg(short, long = "answer", value_name = "KEY=JSON")]
        answers: Vec<String>,
        #[arg(long)]
        mocks: Option<PathBuf>,
        #[arg(long)]
        checkpoints: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Print the JSON Schema of the agent file format.
    Schema,
    /// Generate host types and a typed wrapper (py: Pydantic, ts: TypeScript).
    Codegen {
        file: PathBuf,
        #[arg(long, value_parser = ["py", "python", "ts", "typescript"])]
        lang: String,
        /// Write to this file instead of stdout.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Serve agents over HTTP (REST + SSE, AG-UI, A2A).
    Serve {
        #[arg(long, default_value = "server.agenz.yaml")]
        config: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            std::process::exit(cmd::FAILED);
        }
    };
    // The OTLP exporter batches on the runtime, so install it inside.
    let guard = rt.block_on(async { agenz_cli::telemetry::init() });
    let code = rt.block_on(async move {
        match cli.command {
            Command::Validate { files, json, lenient_env } => cmd::validate(&files, json, lenient_env),
            Command::Run { file, inputs, input_json, mocks, checkpoints, json, quiet } => {
                cmd::run(cmd::RunArgs { file, inputs, input_json, mocks, checkpoints, json, quiet }).await
            }
            Command::Graph { file } => cmd::graph(&file),
            Command::Test { paths, jobs, filter, json } => cmd::test(&paths, jobs, json, filter.as_deref()).await,
            Command::Resume { run_id, agent, answers, mocks, checkpoints, json } => {
                cmd::resume(&run_id, &agent, &answers, mocks.as_deref(), checkpoints.as_deref(), json).await
            }
            Command::Schema => cmd::schema(),
            Command::Codegen { file, lang, out } => cmd::codegen(&file, &lang, out.as_deref()),
            Command::Serve { config } => cmd::serve(&config).await,
        }
    });
    drop(guard);
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    std::process::exit(code);
}
