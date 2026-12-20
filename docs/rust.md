# Agenz for Rust

Agenz is a declarative runtime for customer-facing agents: each agent is one YAML file
with typed data, and it runs exactly as written. The [`agenz`](https://crates.io/crates/agenz)
crate loads an agent file, lets your app
register what the file leaves to it (tools, `run:` handlers, the people it asks), and runs,
streams, resumes and cancels runs in-process on Tokio. The Python and Node packages wrap
this same crate. The full API is on [docs.rs](https://docs.rs/agenz).

## Install

Rust 1.85 or newer.

```bash
cargo add agenz serde_json
cargo add tokio --features macros,rt-multi-thread
```

The `agenz` command (validate, graph, run, test, serve) is a separate crate:

```bash
cargo install agenz-cli
```

## Quick example

`refund-desk.agent.yaml` sorts what the customer wrote, asks the bill leader, and tells
the customer what happened:

```yaml
name: refund-desk
model: anthropic/claude-haiku-5-5       # through OpenRouter: set OPENROUTER_API_KEY
types:
  Decision: one of [approve, reject]
ask:
  customer: pause
  bill_leader: {}                       # the app answers for the bill leader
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

`src/main.rs`:

```rust
use agenz::{Agent, HumanReply};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let desk = Agent::from_file("refund-desk.agent.yaml")
        // The file declares bill_leader `{}`: the app answers for them.
        .person("bill_leader", |question, _cx| async move {
            println!("bill leader asked: {}", question.question);
            Ok(HumanReply::Answer(json!("approve")))
        })
        .build()?;

    let result = desk.run("I was charged twice for order 1042").await?;
    println!("{:?}", result.status); // Completed
    Ok(())
}
```

`cargo run` prints the bill leader's question and `Completed`; the customer was told
"Your refund is on its way."

`build()` checks the registration: it fails with `RegistrationError`, listing everything
that is missing, when the file declares a tool, handler or person the app did not register.

## Tools and handlers

The snippets from here on assume
`use agenz::{Agent, Checkpoints, Event, HumanReply, RunStatus};` and
`use serde_json::json;`.

A tool the file declares `{}` and a `run:` step's handler are async closures that return
JSON:

```rust
let desk = Agent::from_file("refund-desk.agent.yaml")
    .tool("lookup_order", |input, _cx| async move {
        // input is the tool call's arguments, as the model wrote them
        Ok(json!({ "order": input["order"], "amount": 40, "paid_twice": true }))
    })
    .handler("log_refund", |input, state, _cx| async move {
        // input is the step's `with:` value; state is a read-only view of the run
        println!("run {:?} refunds {}", state.run_id, input);
        Ok(json!({ "logged": true }))
    })
    .build()?;
```

## Pause, then resume

When nobody answers a question right away, the run pauses and is saved. Return
`HumanReply::Defer` from a person handler, or declare the person `pause` in the file. The
result lists the open questions; answer them by key:

```rust
let result = desk.run("I was charged twice for order 1042").await?;
if result.status == RunStatus::Paused {
    let ask = &result.pending[0];
    println!("{} is asked: {}", ask.to, ask.question);
    // ...later, when the answer comes back:
    let mut answers = serde_json::Map::new();
    answers.insert(ask.key.clone(), json!("approve"));
    let done = desk.resume(result.run_id, answers).await?;
    println!("{:?}", done.status);
}
```

Runs live in memory by default. With a SQLite store, any process that opens the same file
can resume a run, and each pause is resumed once:

```rust
let desk = Agent::from_file("refund-desk.agent.yaml")
    .checkpoints(Checkpoints::Uri("sqlite://runs.db".into()))
    .build()?;
```

## Stream events

`stream` yields each event as it happens: steps starting and ending, model tokens,
questions, and `RunEnded` last.

```rust
use futures::StreamExt;

let mut events = desk.stream("I was charged twice");
while let Some(ev) = events.next().await {
    if let Event::StepStarted { step, .. } = &ev.event {
        println!("step {step:?}");
    }
}
```

(`cargo add futures` for `StreamExt`.)

## Test without a model

Test files run the agent with mocked model replies, so they need no API key. Run them with
`agenz test tests/`, or from Rust with `agenz::testing`. The format is in
[Test file format](https://vutran1710.github.io/agenz/docs/test-format.html).

## More

- [The agent file reference](https://vutran1710.github.io/agenz/docs/agent-file.html):
  every field and rule
- [docs.rs/agenz](https://docs.rs/agenz): the API, including `get`, `wait` and `cancel`
- [The axum example app](https://github.com/vutran1710/agenz/tree/main/examples/web/axum):
  an HTTP chat backend that pauses and resumes runs across processes
