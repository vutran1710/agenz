# Agenz

Agenz runs agents written as YAML inside your application. An agent file starts at five
lines and grows only as far as the agent needs:
- one piece of text in (plus facts your app passes as `$context`), the last step's result
  out; in between, each step receives what the step before it passed on, as `$input`
  (`$run.input` is the text anywhere);
- named steps run in the order written: `prompt`, `tool`, `ask`, `run`, `return`, and
  ready-made steps with fixed prompts (`type: classify`, `extract`, `guard`, `reply`,
  `summarize`), with cases under `next:` and parallel `next: [a, b]`;
- plain type words (`text`, `yes/no`, `list of text`, `one of [a, b]`), shapes named under
  `types:`, and state that combines writes by word (`list of`, `unique list of`, `total`,
  `highest`);
- telling people as a hook on any step or edge (`say: { customer: "Refunded." }`), and a
  model that can ask or tell people itself (`tools: [ask.customer]`);
- typed answers checked by the engine, not trusted to the prompt;
- cycles bounded by the run's step limit, every step and run by limits and timeouts;
- every tool the agent may call (`command`, `http`, `mcp`, or your app) and every person
  it may ask (`http`, `pause`, the terminal, your app, or a plugin such as Slack written
  in Python, TypeScript or Rust);
- prompts inline, or as `<step>.md` files in a `prompts/` folder.

A Rust core loads and validates the file, then runs it on Tokio. Python and TypeScript
bindings, a CLI and an HTTP server (REST + SSE, AG-UI, A2A v1.0) sit on top of the same
engine, so an agent behaves the same embedded or served.

```yaml
name: hello
model: anthropic/claude-haiku-5-5
steps:
  greet:
    prompt: "Say hi to {{ $input }}"
```

Website and docs: <https://vutran1710.github.io/agenz/>

```bash
pip install agenz             # Python 3.10+
npm install agenz               # Node.js 18+
cargo add agenz --git https://github.com/vutran1710/agenz
```

- Specification: [`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md)
- Design: [`docs/design/`](docs/design) — architecture, core types, dependencies,
  protocols, decisions (D-1…), test format
- Plan: [`docs/plan.md`](docs/plan.md)

## Command line

```bash
cargo install agenz-cli --git https://github.com/vutran1710/agenz   # installs `agenz`

agenz init hello                           # a starter agent, every optional field explained
agenz validate hello.agent.yaml            # every validation rule; --json for tools
agenz graph hello.agent.yaml               # Mermaid flowchart
agenz test conformance/ examples/          # test files + invalid fixtures, in parallel
agenz run hello.agent.yaml "Ada" --context plan=pro --mocks mocks.yaml
agenz resume <run_id> --agent support.agent.yaml --answer 'decide="approve"'
agenz codegen hello.agent.yaml --lang py|ts   # Pydantic models / TS types + typed wrapper
agenz schema                               # JSON Schema for editor support
agenz serve --config server.yaml          # REST + SSE, AG-UI, A2A
```

Set `AGENZ_LOG=debug` for logs. When `OTEL_EXPORTER_OTLP_ENDPOINT` is set, spans for runs,
steps, model attempts and host callbacks are exported over OTLP/HTTP.

See [`examples/support`](examples/support) for an agent with tools, a review loop and a
person's decision, plus its tests and mocks.

## Embedding (Rust)

```rust
use agenz::{Agent, HumanReply, RunInput};
use serde_json::{Map, json};

let support = Agent::from_file("support.agent.yaml")        // runs kept in memory by default
    .tool("lookup_invoice", |input, _cx| async move { Ok(json!({"amount": 40, "status": "paid"})) })
    // Optional: answer the person `moderator` here. Without it the run pauses on their ask.
    .person("moderator", |req, _cx| async move { Ok(HumanReply::Answer(json!("approve"))) })
    .build()?;                                     // fails listing every missing tool/handler/person

let context = Map::from_iter([("customer_id".to_string(), json!("c1"))]);
let result = support.run(RunInput::new("I was charged twice").with_context(context)).await?;
// result.status: completed | paused | failed | stopped; result.output / pending / error / meta
let next = support.resume(result.run_id, answers).await?;  // answers by step name: {"refund": "approve"}
```

Python (`bindings/python`, PyO3 + maturin) and TypeScript (`bindings/node`, napi-rs) expose
the same operations: load, register, run, stream, resume, cancel, get and wait.

## In a web app

Runs are kept in memory by default, which is enough for one process. With the sqlite
checkpoint store (`checkpoints: { store: sqlite }` in the file, or `checkpoints="sqlite"`
from the host; both mean `agenz.db`, created if missing), any number of processes share
runs: one starts a run,
another resumes it, and when two try to resume the same pause exactly one does. Each of
these apps runs the same agent, and CI runs its smoke test:

- [`examples/web/fastapi`](examples/web/fastapi): FastAPI with several uvicorn workers and
  runs started in separate processes
- [`examples/web/axum`](examples/web/axum): axum, with several server processes on one
  database

To try an agent in a browser, [`examples/web/chat`](examples/web/chat) is a Next.js chat on
a refund agent with a guard, a classify step and two people, with its graph drawn live
as it runs. It needs an OpenRouter key.

## Repository layout

```
crates/
  agenz-model     domain: ids, types + reducer laws, Program, events, errors
  agenz-ports     traits the engine calls out through (LlmAdapter, Host, CheckpointStore, Clock) + Cx
  agenz-expr      `$` expressions (typed CEL subset) and templates (minijinja)
  agenz-loader    YAML -> validated Program, all validation rules, Mermaid
  agenz-engine    execution on Tokio: steps, cycles, limits, asks, parallel branches, checkpoints
  agenz-gateways  OpenAI-compatible, Anthropic, OpenRouter, Cloudflare AI Gateway adapters
  agenz-tools     Host from configuration (HTTP, MCP) for server mode; asks over `http` channels
  agenz-stores    memory and sqlite checkpoint stores
  agenz           facade: AgentBuilder/Agent, host composition, test runner
  agenz-cli       the `agenz` command
  agenz-server    HTTP server: REST + SSE, AG-UI, A2A, auth, admission control
  agenz-testkit   fakes for every port (dev-only)
bindings/python     PyO3 binding + `agenz` Python package
bindings/node       napi-rs binding + `agenz` npm package
conformance/        agents, test files and invalid fixtures every binding must pass
examples/           an agent with tests and mocks; web apps for FastAPI, Next.js and axum
schema/             JSON Schema of the agent file format (a copy of crates/agenz/schema)
site/               the website: landing page (its demo replays a run recorded by
                    record_demo.py), and build.py renders the docs from this repo
scripts/            layer check, set_version.py, release smoke tests
layers.toml         crate layers and dependency allowlists (scripts/check_layers.py)
```

Dependencies point down the layers only, delivery crates use only the facade, and each crate
may use only its allowlisted third-party crates. CI checks all of this
(`python3 scripts/check_layers.py`).

## Development

```bash
cargo test                               # core crates, conformance suite included
cargo clippy --workspace --all-targets --exclude agenz-py --exclude agenz-node
python3 scripts/check_layers.py
```

Binding builds and tests are described in `bindings/python/README.md` and
`bindings/node/README.md`. Publishing to PyPI and npm is described in
[`docs/releasing.md`](docs/releasing.md); changes are listed in [`CHANGELOG.md`](CHANGELOG.md).
