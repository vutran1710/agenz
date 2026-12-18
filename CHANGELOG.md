# Changelog

All notable changes to Agenz. Versions follow [Semantic Versioning](https://semver.org);
the Python package, the npm packages and the Rust crates share one version.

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
