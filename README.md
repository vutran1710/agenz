<!-- registry-header: GitHub, crates.io, PyPI and npm show this block; the docs site drops it -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://vutran1710.github.io/agenz/assets/logo/agenz-logo-white.png">
  <img alt="Agenz" src="https://vutran1710.github.io/agenz/assets/logo/agenz-logo.png" width="220">
</picture>

[![crates.io](https://img.shields.io/crates/v/agenz.svg)](https://crates.io/crates/agenz)
[![docs.rs](https://img.shields.io/docsrs/agenz)](https://docs.rs/agenz)
[![PyPI](https://img.shields.io/pypi/v/agenz.svg)](https://pypi.org/project/agenz/)
[![npm](https://img.shields.io/npm/v/agenz.svg)](https://www.npmjs.com/package/agenz)
[![CI](https://github.com/vutran1710/agenz/actions/workflows/ci.yml/badge.svg)](https://github.com/vutran1710/agenz/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/vutran1710/agenz/blob/main/LICENSE)

![A refund-desk run: the customer's message, the agent's replies, and the step it is on lit up in the agent's graph](https://vutran1710.github.io/agenz/assets/demo.gif)
<!-- /registry-header -->

Agenz is for building **customer-facing agents**: the support chat, the refund desk, the
booking assistant. Agents your customers talk to have to be predictable, so in Agenz each
one is a YAML file you can read end to end. Every step, branch and hand-off to a person is
in it, and the model decides only where the file lets it. Agenz runs the file inside your
Rust, Python or Node app.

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
- **Splits one message into parallel work** (`split:`) and joins the results.
- **Tests without a model**: mocked runs in test files, `agenz test`.

## Install

| | |
|---|---|
| Rust | `cargo add agenz` |
| Python 3.10+ | `pip install agenz` |
| Node.js 18+ | `npm install agenz` |
| Command line | `cargo install agenz-cli` |

Prebuilt packages cover macOS and Linux (x86-64 and arm64).

## Quick start

Save the agent above as `refund-desk.agent.yaml`, set `OPENROUTER_API_KEY`, add Tokio
(`cargo add tokio --features macros,rt-multi-thread`), and run it:

```rust
use agenz::Agent;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let desk = Agent::from_file("refund-desk.agent.yaml").build()?;
    let result = desk.run("I was charged twice for order 1042").await?;
    // Paused: the bill leader is asked. `result.pending` holds the question.
    println!("{:?} {:?}", result.status, result.pending);
    Ok(())
}
```

Answer the pause with `desk.resume(result.run_id, answers)`, from this process or any other
that shares the checkpoint store. Python and Node have the same calls: load, register, run,
stream, resume.

From the command line:

```bash
agenz validate refund-desk.agent.yaml     # check the file
agenz graph refund-desk.agent.yaml        # draw every route it can take (Mermaid)
agenz run refund-desk.agent.yaml "I was charged twice"
agenz test tests/                         # mocked runs, no model calls
agenz serve --config server.yaml          # REST + SSE and AG-UI over HTTP
```

## Documentation

- [Docs and a live demo](https://vutran1710.github.io/agenz/)
- [The agent file](https://vutran1710.github.io/agenz/docs/agent-file.html): every field and rule
- Guides for [Rust](https://vutran1710.github.io/agenz/docs/rust.html),
  [Python](https://vutran1710.github.io/agenz/docs/python.html) and
  [Node.js](https://vutran1710.github.io/agenz/docs/node.html); the Rust API on
  [docs.rs](https://docs.rs/agenz)
- Example apps: [FastAPI](https://github.com/vutran1710/agenz/tree/main/examples/web/fastapi),
  [axum](https://github.com/vutran1710/agenz/tree/main/examples/web/axum), and a
  [Next.js chat](https://github.com/vutran1710/agenz/tree/main/examples/web/chat) with its
  graph drawn live
- [Changelog](https://github.com/vutran1710/agenz/blob/main/CHANGELOG.md)

## Contributing

Bug reports and pull requests are welcome. See
[CONTRIBUTING.md](https://github.com/vutran1710/agenz/blob/main/CONTRIBUTING.md) for the
repository layout and how to build and test.

## License

Apache-2.0. See [LICENSE](https://github.com/vutran1710/agenz/blob/main/LICENSE).
