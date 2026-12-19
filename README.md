# Agenz

Agenz is for building **customer-facing agents**: the support chat, the refund desk, the
booking assistant. Agents your customers talk to have to be predictable, so in Agenz each
one is a YAML file you can read end to end. Every step, branch and hand-off to a person is
in it, and the model decides only where the file lets it. Agenz runs the file inside your
Python, Node or Rust app.

```yaml
name: refund-desk
model: anthropic/claude-haiku-5-5
types:
  Decision: one of [approve, reject]
ask:
  customer: pause
  bill_leader: pause
steps:
  topic:
    type: classify
    next:
      refund: approval
      off_topic: { to: end, say: { customer: "I can only help with refunds." } }
  approval:
    ask: { bill_leader: "Refund it? They wrote: {{ $run.input }}" }
    choices: Decision
    next:
      approve: { to: end, say: { customer: "Your refund is on its way." } }
      reject: { to: end, say: { customer: "We can't refund this order." } }
```

- **Sorts what customers write** with ready-made steps (`classify`, `guard`, `extract`,
  `reply`, `summarize`) that treat what the customer wrote as data, not instructions.
- **Puts people in the loop**: ask the customer or a colleague, and tell them what
  happened, from any step or edge (`say: { customer: … }`).
- **Checks the model's answers** against the types you declare, and bounds every run.
- **Tests without a model**: mocked runs in test files, `agenz test`.

Docs and a live demo: <https://vutran1710.github.io/agenz/>

```bash
pip install agenz       # Python 3.10+
npm install agenz       # Node.js 18+
cargo add agenz --git https://github.com/vutran1710/agenz
```

## Command line

```bash
cargo install agenz-cli --git https://github.com/vutran1710/agenz
agenz init hello                    # a starter agent
agenz validate hello.agent.yaml     # check it
agenz graph hello.agent.yaml        # Mermaid flowchart
agenz test tests/                   # mocked runs
agenz run hello.agent.yaml "Ada"
agenz serve --config server.yaml    # REST + SSE, AG-UI
```

## In your app

```rust
use agenz::{Agent, RunInput};

let desk = Agent::from_file("refund-desk.agent.yaml").build()?;
let result = desk.run(RunInput::new("I was charged twice")).await?;
// paused on the bill leader: resume with their answer
let done = desk.resume(result.run_id, answers).await?;
```

Python and TypeScript have the same operations: load, register, run, stream, resume. Runs
live in memory; with `checkpoints="sqlite"` several processes share them, and each pause
is resumed once ([FastAPI](examples/web/fastapi), [axum](examples/web/axum)).
[`examples/web/chat`](examples/web/chat) is a Next.js chat on a refund agent, with its
graph drawn live (needs an OpenRouter key).

Reference: [the agent file](docs/spec/agenz-v1.md), [design notes](docs/design).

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
