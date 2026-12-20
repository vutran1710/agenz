# Changelog

All notable changes to Agenz. Versions follow [Semantic Versioning](https://semver.org);
the Python package, the npm packages and the Rust crates share one version.

## 0.6.0

- **`split:` starts several steps at once, each with its own message.** Where
  `next: [a, b]` gives every branch the same value, `split: { billing: $output.billing,
  shipping: $output.shipping }` gives each branch its own `$input`, so one customer
  message holding several requests runs as one branch per request. A null value skips
  its branch; the branches meet at a join as before. `agenz graph` labels each branch
  with its value and `agenz explain` lists them.
- **`$output` is a step's own result** once its action is done: in `say:`, `match:`, a
  case's `say:`, `split:` and `meta:`. Read anywhere else, it is a load error that says
  where it can be read.
- **`output` is now a reserved name.** A step or field named `output` must be renamed.
- **The Rust crates are on crates.io.** `cargo add agenz` for the library and
  `cargo install agenz-cli` for the `agenz` command, instead of installing from git.
  For Rust users of `agenz-model`: `Target::Parallel` has a new `with` field, and
  `Target` no longer implements `Eq`.

## 0.5.1

- **A way out at a prompt step's tool-round limit: `on_max_tool_rounds`.** A model
  that kept calling tools past `max_tool_rounds` failed the step, and its `on_error`
  target never saw what the model had read. A prompt step may now write
  `on_max_tool_rounds: <step>` (or `end`, or `{ to: …, say: { … } }`): the extra calls
  are not made, the step ends without a result, and the target receives the work so far
  as `$input`: `{ input, calls: [{ tool, with, result }] }`. Ending at `end`, the run
  completes with `meta.stopped_by: max_tool_rounds:<step>`. Without it, nothing changes.
  `agenz graph` draws the edge and `agenz explain` shows it.
- **Tests:** `mock.calls.<step>` may be a list of rounds, so a test can drive a model
  past its tool-round limit.

## 0.5.0

Every value now has `_meta` beside it, with `confidence`, so a step can tell how sure the
steps before it were. Agent files from 0.4.0 load unchanged; read the note on custom
gateways below.

- **`_meta` and `confidence` on every value.** `$x._meta.confidence` (from 0 to 1) is
  always there, and `_meta` never shows in the value itself, so types and `returns:`
  ignore it. Route on it like on anything else: `match: $invoice._meta.confidence >= 0.7`.
- **Where confidence comes from.** A model step rates its own answer in the same call.
  A tool or `run:` handler can return a top-level `_meta`, which is lifted off the
  result. A person's answer is rated 1, and a timed-out ask's default 0.
- **How it combines.** A step is as sure as the least sure value it read.
  `meta: { confidence: max | avg | 0.8 | "<expression>" }` changes that, and other keys
  of `meta:` add facts (`meta: { source: crm }`). Fields keep their writes' `_meta`;
  parallel branches keep their own.
- **New helpers** `min`, `max` and `avg` take a list of numbers.
- **Every loop ends by itself: `max_runs` and `on_max` are back.** Each step runs at
  most `limits.max_runs` times per run (5 by default), or its own `max_runs:`. A step
  that would run once more takes its `on_max:` instead: the end of the run by default,
  or a step, optionally with a message (`on_max: { to: end, say: { customer: … } }`).
  Ending there, the run completes with the last result, and `meta.stopped_by` is
  `max_runs:<step>`. A loop that keeps failing (`on_error` back to the same step) fails
  there with its last error instead, and in a parallel branch the end is no way out, so
  the branch fails.
  - **Upgrading:** a loop that relied on `limits.max_steps` to stop it, or that runs one
    step more than 5 times on purpose, needs `max_runs:` on that step (or a higher
    `limits.max_runs`).
- **`NoExit` (a warning)** names the steps of a loop with no written way out, such as
  `a → b → a`: it ends only at a step's run limit, which is usually a missing edge.
- **Results and events**: `RunResult.output_meta` (Python `output_meta`, Node
  `outputMeta`) and `step_ended.meta`. Test files can check them with `expect.meta: {
  <step>: { confidence: … }, output: { … } }`, and `mock.confidence` now works for any
  model step.
- **New load errors**: `ReservedField` (a `return:` or `with:` record has a `_meta` key)
  and `InvalidMeta` (a `meta.confidence` that is not `min`, `max`, `avg`, a number from 0
  to 1 or a number expression).
- **What the model is sent.** Every model step now ends its system text with a short
  rating instruction. A typed answer's response format is `{ answer, confidence }`,
  unwrapped by the engine; a free-text reply ends with a `confidence: <0..1>` line that
  is stripped and never streamed (a reply without one is rated 0.5). `agenz explain`
  shows both.
  - **Upgrading a custom gateway or a scripted test model:** a typed answer must now come
    as `{"answer": …, "confidence": …}`; one without `confidence` is asked again, like any
    answer that does not fit. Real models follow the response format and need no change.

## 0.4.0

Breaking: `say` is a hook, asks name each person with their question, and `max_runs` /
`on_max` are gone. Read the upgrade notes below.

- **`say` is a hook, not a step.** Any step can tell people something: `say_before:` once
  the step has its input, `say:` after it succeeds (its messages can read the step's
  result). A `next:` case or an `on_error:` target written `{ to: step, say: { … } }`
  tells as the run takes that edge. The value is `{ person: message }`, or
  `{ person: { message, metadata } }` to send data along. The `said` event, the `http`
  POST and a plugin's `say` carry `hook` (`before`, `after`, `edge`, `tool`) and
  `metadata`; the message key is `<step>#<n>.<hook>.<person>`.
  - **Upgrading:** a `say: person` step with `message:` becomes a `say:` hook on the step
    before it, or a `say:` on the edge that led to it (`reject: { to: end, say: { customer:
    "…" } }`). A step with only hooks still works, for a message tied to no work.
- **Asks name each person with their question**: `ask: { bill_leader: "Refund?" }`.
  Several people: `ask: { admin: "…", mod: "…" }`, each with their own words.
  - **Upgrading:** `ask: person` + `question: "…"` becomes `ask: { person: "…" }`; `ask:
    [a, b]` + `question:` becomes a map. `confirm: { admin: "…" }` on a tool works as
    before. `extract`'s `ask: customer` stays a name.
- **A prompt's model can ask and tell people**: `tools: [ask.customer]` (or `[ask]`, the
  model naming who) gives it `ask(question, choices?, pick?, allow_other?)`; the run
  pauses for the answer (key `<step>.ask.<n>`), which becomes the call's result. `tools:
  [say.customer]` (or `[say]`) gives it `say(message, metadata?)`. A clarifying question is
  now a prompt step whose reply goes on to the next step.
- **`max_runs` and `on_max` are removed.** A cycle needs no marked step: `limits.max_steps`
  bounds every run. To leave a cycle sooner, route on `$run.runs.<step>`: `match:
  [$review.ok, $run.runs.reply < 3]`. `UnboundedCycle` is gone, and `stopped_by` is never
  `max_runs:<step>`.
  - **Upgrading:** delete `max_runs:` and `on_max:`, and add the count to the `match:` of
    the step that loops back (`agenz validate` names both keys).
- **Typed answers are checked by the engine.** When a model's answer does not fit
  `returns:` (or a `classify`, `extract` or `guard` answer is malformed), it is shown the
  problem and asked again, twice at most, before the step fails with `InvalidOutput`.
  There is no setting; mocked answers are never asked again.
- A step's output reaches the next step whole, once the step has ended; streamed tokens
  are events only.
- `Agent.graph()` (Python, TypeScript, Rust) returns the agent's Mermaid flowchart, as
  `agenz graph` prints it.

## 0.3.0

Breaking: `$input` after the first step is now what the step before passed on.
Read the upgrade notes below.

- **Steps form a pipeline.** Each step receives one value, `$input`: what the user typed for
  the first step, otherwise what the step before it passed on. What the user typed is
  `$run.input` anywhere. A step that only decides (a routing step, `classify`, `guard`)
  passes its input through, so the step after a guard works on the message; an `ask`
  passes on the answer (an answer in the person's own words as plain text); every other
  step passes on its result. `$input` is typed per step, so `$input.order_id` after an
  `extract` is checked at load.
  - **Upgrading:** a step that is not first and means what the user typed must now say
    `$run.input` (in its prompt, `with:`, question or prompt file), and a ready-made step
    there needs `from: $run.input`. `agenz validate` catches the cases where the types
    differ; read the others.
  - A `tool` step with no `with:` sends `$input` when the tool's `input:` has a required
    field; a tool whose input has no required field is still sent `{}`.
  - `type: reply` takes `from:` (default `$input`).
  - A step where parallel branches meet, and any step it passes its empty input on to,
    cannot read `$input`: new load error `JoinInput`.
  - Runs paused by 0.2 resume with `$input` as what the user typed, as before.
- **`say:` tells a person something without waiting**: `say: <person>` and a `message:`
  template. The result is the message; the step passes on what it received. The run's
  stream gets a `said` event once the message is delivered (AG-UI: a `CUSTOM` event
  `agenz.said`); `http` people get a
  POST of `{"type": "say", ...}`; a channel plugin may implement `say(person, request)`
  (Rust `HumanChannel::say`, Python and Node plugins). Mocked runs reach no channel.
- **`type: classify` never asks.** Classification is the model's own decision: one model
  call, and below `min_confidence` the result is the last case. `ask:` and `language:` on a
  classify step are now load errors that say to remove them; `extract` keeps both. To
  upgrade, delete those two keys and make sure the last case is your catch-all.
- **Tests:** a `mock.confidence` list is read one per run of the step (like `sequences`),
  not one per model call.
- `agenz explain` shows what an unsure classify step does: the last case.
- The chat demo: a vague message ("delivery issue") goes to a new last case, `unclear`. A
  `clarify` step asks the customer what went wrong (a button per problem, or their own
  words, which a second classify step sorts). An off-topic message is refused.

## 0.2.0

- **Ready-made steps:** `type: classify`, `extract`, `guard`, `reply` and `summarize` do a
  common job with a prompt fixed inside Agenz; the file names the job, never the
  instructions. `classify` sorts free text into its `next:` cases and, when unsure, asks
  its `ask:` person to pick; `extract` fills a record type and asks for missing required
  fields; `guard` flags injection, abuse and requests for private data; `reply` answers
  from given facts only; `summarize` shortens. `language:` asks people in their language.
  `agenz explain <file> <step>` prints a step's settings, prompt and questions.
- **Breaking:** the `classify:` action is removed; use `type: classify`, whose categories
  are names only (no descriptions, no `unsure:`; when unsure, the result is the last case).
  A file that still uses it fails to load, with a message naming the replacement.
- **Breaking:** names are `snake_case` (type names PascalCase), at most 3 words and 24
  characters (`InvalidName`).
- **Breaking:** checkpoints from 0.1.x don't resume on 0.2.0.
- `mock.confidence` takes a list, one value per model call.
- In test files, a `pending:` item may be an object matched against the pending request
  (`{ key: topic, question: { contains: … } }`), and a `live: true` test reads the
  process environment (its own `env:` wins), so `OPENROUTER_API_KEY=… agenz test live/`
  works.
- A step that asked several times answers afresh on its next run in a cycle: answers are
  used up when the step ends, whichever pause they came in.

## 0.1.1

- `command` tools find programs by name when the app passes its own `env`
  (`agent(path, { env: { KEY: ... } })`): a program gets the process's `PATH` when the
  agent's environment has none. Before, `command: [node, ...]` failed with "cannot
  start `node`".

## 0.1.0

The first release of Agenz v1, as specified in
[`docs/spec/agenz-v1.md`](docs/spec/agenz-v1.md).

- **Agent file format v1.** An agent is a `*.agent.yaml` file, or a folder with
  `agent.yaml`. A run takes text (`$input`) plus optional facts from the app
  (`$context`) and returns its last step's result. Steps run in the order written; each
  does one thing (`prompt`, `classify`, `tool`, `ask`, `run` for a handler in the app,
  `return`, or a `match:` that only routes) and keeps its result under its own name, or
  under `save:`. `next:` picks the next step, branches with `next: [a, b]`, and joins
  with `wait:`. Shapes are named under `types:`; state fields under `state:` have
  reducers. `$` expressions and `{{ }}` templates are checked when the file loads.
  People are listed under `ask:` (`http` with a `url` and `requests`-style extras,
  retried; `pause`; answered in code; or a plugin kind written in Python, TypeScript or
  Rust); a file without `ask:` can ask its `user`. Prompts are inline or in a `prompts/`
  folder of `<step>.md` files. Tools come from the app, a command, an HTTP endpoint or
  an MCP server. Checkpoints are in memory by default, or sqlite (`agenz.db` unless a
  path is given). Every validation rule is reported together when a file loads.
- **Rust.** The engine on Tokio, the facade crate `agenz`, and model gateways for
  OpenAI-compatible APIs, Anthropic, OpenRouter and Cloudflare AI Gateway, with retries
  and fallbacks.
- **CLI.** `agenz`, with `init`, `validate`, `graph`, `run`, `resume`, `test`, `schema`,
  `codegen`, `migrate` and `serve`. Tests are `*.test.yaml` files. Mocked tests run on a virtual clock. OpenTelemetry traces are
  exported over OTLP.
- **Server.** `agenz serve`: REST with server-sent events, AG-UI 1.0 and A2A v1.0.
  Also API key and JWT auth, admission control, Prometheus metrics, and tools as HTTP
  calls or MCP servers from configuration.
- **Python.** `pip install agenz`: a PyO3 binding with an asyncio API.
- **Node.js.** `npm install agenz`: a napi-rs binding with a TypeScript API, prebuilt for
  macOS (arm64, x64) and Linux glibc (x64, arm64). Windows is not supported on npm.
- **Several processes on one store.** Resuming a run first claims its checkpoint, so when
  several processes resume the same pause, exactly one does and the others get
  `NotPaused`. Example apps for FastAPI, Next.js and axum show it working, and CI tests
  them.
