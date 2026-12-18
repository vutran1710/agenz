# agenz

Run Agenz agents in-process from Node.js. The core runtime is the Rust facade crate
`agenz`, compiled into a native addon with [napi-rs](https://napi.rs) v3. A small
TypeScript layer on top gives you the API from the spec ("Runtime API, bindings and events").

```sh
npm install agenz
```

Prebuilt addons ship for macOS (arm64, x64) and Linux glibc (x64, arm64); npm installs
only the one for your platform (`agenz-<platform>`). Windows is not supported: npm refuses
to install the package there.

```ts
import { agent, Defer } from "agenz";

const support = await agent("support.agent.yaml", { checkpoints: "sqlite:///runs.db" });
// A tool the agent file declares `{}`; the options describe it to the model when the file does not.
support.tool("send_email", async ({ to, body }, ctx) => mail.send(to, body, { signal: ctx.signal }), {
  description: "Email the customer",
});
// A `run:` handler gets the step's `with:` value and a view of the run; it returns the step's result.
support.handler("log_conversation", async (input, state) => ({ logged: await log.write(state.runId, input) }));
// Answer the questions put to `customer` (a person in the `ask:` block) in code, or defer them.
support.person("customer", async (req) => { await chat.send(req); return Defer; });

// A run takes text (`$run.input`, the first step's `$input`) and the app's facts (`$context`).
const result = await support.run("I was charged twice", { context: { customer_id: "c1" } });
if (result.status === "paused") {
  // `pending[0].to` says who is asked; answer by the ask's key.
  await support.resume(result.runId, { [result.pending[0].key]: "approve" });
}

for await (const ev of support.stream("hi", { context: { customer_id: "c1" } })) console.log(ev.type);
await support.get(result.runId);                  // the latest result, from any process
await support.wait(result.runId, { timeout: 30 }); // seconds
await support.cancel(result.runId);
```

The API:

| | |
| --- | --- |
| `agent(path, options?)` | Load `*.agent.yaml` (or a folder's `agent.yaml`). Options: `checkpoints`, `env`, `pollIntervalMs`, and to register up front `tools`, `handlers`, `people`, `llms`, `channels` |
| `.tool(name, fn, { description?, inputSchema? }?)` | `fn(input, ctx)`: a tool declared `{}` |
| `.handler(name, fn)` | `fn(input, state, ctx)`: a `run:` step; returns the step's result |
| `.person(name, fn)` | `fn(request, ctx)`: answers the questions put to `name` (or `user`); an answer or `Defer` |
| `.llm(gateway, fn)` | `fn(request, ctx)`: the model behind a `type: custom` gateway |
| `.channel(plugin)`, `.channel(kind, ask)` | A channel plugin (below) |
| `.check()` | Seal the agent and check the registration |
| `.run(input?, { context?, signal? })` | A `RunResult` |
| `.stream(input?, { context?, signal? })` | The run's events; the last is `run_ended` |
| `.resume(runId, answers, { signal?, allowUpgrade? })`, `.streamResume(...)` | Answer by ask key and continue |
| `.get(runId)`, `.wait(runId, { timeout? })`, `.cancel(runId)` | Read, wait for (seconds) or cancel a run |
| `.name`, `.requirements`, `.people`, `.warnings`, `.sealed` | What the file is and needs |

Callbacks may be sync or async, and get the call context last: `runId`, `step`, `branch`,
`attempt`, `deadlineMs`, `traceparent` and `signal`, an `AbortSignal`. `index.d.ts` holds the
complete public types: `RunResult`, `AskRequest`, the `RunEvent` union,
`ChatRequest`/`ChatResponse`, the callback signatures and the error classes.

## Building from source

Requirements:

- Rust toolchain, 1.85 or newer (the workspace `rust-version`)
- Node.js 18 or newer (developed and tested on Node 22)
- npm

From `bindings/node/`:

```sh
npm install                 # @napi-rs/cli, typescript, vitest, @types/node
npm run build               # release addon + TypeScript wrapper
```

The build runs in two steps, and you can run each one on its own:

| Script | Does |
| --- | --- |
| `npm run build:native` | `napi build --platform --release` writes `native/agenz.<platform>.node`, the `native/index.js` loader and `native/native.d.ts` |
| `npm run build:native:debug` | the same, as a debug build (faster to compile) |
| `npm run build:ts` | `tsc` compiles `src-ts/` to `dist/` |
| `npm run typecheck` | type-checks the wrapper and the tests |

Everything in `native/` and `dist/` is generated, so it is git-ignored.

## Test

```sh
npm test                    # vitest: conformance suite + host-callback tests
cargo test -p agenz-node  # Rust unit tests (rstest tables)
cargo clippy -p agenz-node --all-targets -- -D warnings
```

`npm test` runs against the built package (`index.js` → `dist/` → `native/`), so build it
first. The test files are:

- `test/conformance.test.ts`: one test per `conformance/tests/*.test.yaml` and one per
  invalid fixture (`conformance/invalid/*.agent.yaml`, or `<name>/agent.yaml`), each
  titled by its name and run through the native `runTests` (the facade's `testing`
  module). Fixtures with a `# skip:` header are reported as skipped.
- `test/callbacks.test.ts`: tools (sync, async, failing, with options), `run:` handlers
  (their `with:` input, the frozen state view, any result), person handlers (each answer
  shape, answered by the `user` handler and through `resume`, plus `Defer`), tool
  confirmations, parallel branches, and custom gateways (requests, replies, the model's
  tool calls, retries).
- `test/people.test.ts`: who answers a question. `people` lists everyone the agent may
  ask, in file order, and `requirements.people` those declared `{}`. Questions to `user`,
  a `pause` person and a `{}` person are answered by their own handler and nobody else's;
  without one, the first two pause and the last fails the check (`missingPeople`);
  misspelt names fail it too (`unknownPeople`). An `http` person is asked through a local
  `node:http` server: answered at once, retried after a 503, paused on a 2xx without an
  answer, skipped when a handler answers, failed on a 400. A `slack` person fails the
  check (`missingChannels`) unless an `oncall` handler answers for them.
- `test/channels.test.ts`: channel plugins, through each registration form (plugin
  object, `channel(kind, ask)`, the `channels` option): answering, deferring and
  failing, what `ask` receives (person with resolved config, request, ctx), `resume`
  after a deferral, a person handler winning over the plugin, `check` (once per person,
  rejections as Config errors, a returned Promise refused), `missingChannels`,
  replacing a plugin and the built-in `http`, and invalid registrations.
- `test/runs.test.ts`: every way of cancelling a run or a resume, step timeouts aborting
  `ctx.signal`, `cancel`/`wait` on runs in flight on each store, stream event order,
  `streamResume`, and checkpoints read through `get`/`wait`.
- `test/errors.test.ts`: each error kind mapped to its JS class and `code` (including
  inputs that are not text and contexts that are not objects), `allowUpgrade` through
  `resume` and `streamResume`, registration (D-20), invalid registrations, and `env`.

Shared cases are written as `test.each`/`describe.each` tables with `$name` titles.

## Layout

```
Cargo.toml, build.rs      the agenz-node cdylib (depends only on the `agenz` facade)
src/lib.rs                napi exports: completeCall, agentSwarm
src/agent.rs              NativeAgent, CancelToken, options parsing, sealing (D-20)
src/bridge.rs             JsHost: implements agenz::ports::Host by calling into JS
src/channel.rs            NodeChannel: implements agenz::HumanChannel for JS plugins
src/stream.rs             NativeRunStream (events + final result)
src/errors.rs             AgentError/EngineError -> coded JSON error messages
src/testing.rs            runTests (agenz::testing::{discover, run_all})
src-ts/native.ts          layer 1: loads native/index.js, typed native surface
src-ts/errors.ts          layer 2: AgentError / LoadError / RegistrationError
src-ts/convert.ts         layer 2: wire (snake_case) -> public (camelCase) shapes
src-ts/host.ts            layer 3: Defer, callback table, dispatcher, ctx and StateView
src-ts/agent.ts           layer 4: agent(), Agent, the event stream
src-ts/index.ts           public entry point
index.js, index.d.ts      package entry point and public types
```

## How it works

**Threading.** The core runs on the multi-threaded Tokio runtime that napi-rs owns
(`tokio_rt` feature). JavaScript callbacks always run on the Node main thread. When the
engine calls a tool, handler, person handler, channel plugin or custom gateway, `JsHost` (or
`NodeChannel`, for a plugin) posts one JSON message
(`{op:"call", id, kind, name, payload, ctx}`) through a single `ThreadsafeFunction`. That
function is *weak*, so an idle agent does not keep the process alive. The TypeScript
dispatcher runs the callback, awaits it if it is async, and answers with
`completeCall(id, envelope)`, which resolves a oneshot channel the Rust future is waiting
on. Every value crosses the boundary as a JSON string, so no JS handle is ever held or
dropped off the main thread.

**Cancellation, from the engine to JS.** Each in-flight call has an `AbortController`. If
the engine cancels the step (the run is cancelled, a step or group `timeout` passes, a
fail-fast sibling branch fails, or a `join: first`/`at_least` race is already won), the Rust
future is dropped. Its guard then posts `{op:"abort", id}`, and
`ctx.signal` aborts with an `AbortError`. Calls and aborts go through the same queue, so an
abort never arrives before its call.

**Cancellation, from JS to the engine.** The `signal` option of `run`, `stream`, `resume`
and `streamResume` is linked to the run's `CancellationToken`. A signal that is already
aborted stops the run before its first step. `agent.cancel(runId)`, `stream.cancel()` and
breaking out of a `for await` loop all cancel too. The run then ends as
`status: "stopped"` with `meta.stoppedBy: "cancelled"`. For a run started by the same agent
object, `cancel(runId)` resolves with that final result, and `wait(runId)` waits for the
run itself, even before its first checkpoint.

**People.** The agent file's `ask:` block names everyone it may ask (`agent.people`); without
one there is a single implicit person, `user`. A question (an `ask:` step, an inline
`ask.<person>(...)`, or a tool's `confirm:`) goes to the handler registered with
`agent.person(name, fn)` for that person. Without one, it goes through the person's channel,
and otherwise the run pauses until `resume` brings the answer, by the ask's key
(`pending[i].key`: the step name, `<step>.<path>` inline, `<step>.confirm` for a
confirmation). `AskRequest.to` names who is asked and `kind` says whether it is an ask or a
tool confirmation (`{ type: "confirm", tool, input }`). A handler can also return `Defer`
to pause the run.

A person's channel is what follows their name: `{}` means the app delivers the question, so a
handler is required (`RegistrationError.missingPeople`); `pause` always pauses; `cli` pauses
here (only the CLI has a terminal). `http: <url or options>` is built in: the `AskRequest`
is POSTed to the URL, and a response `{"answer": ...}` answers it while any other 2xx pauses
the run until `resume`; the options are named like Python `requests` arguments (`url`,
`headers`, `params`, `auth`, `timeout`, ..., plus `retry`). Other kinds (`slack: {...}`,
`telegram: {...}`, ...) need a channel plugin (below). Without one, such a person needs a
`person` handler, or the check fails with `RegistrationError.missingChannels`
(`["oncall (slack)"]`).

**Channel plugins.** A channel plugin serves one kind: it puts questions to the people
declared with that kind. Register a plugin object, or just a kind and an `ask`:

```ts
import { agent, Defer, type Channel } from "agenz";

// ask:
//   oncall:
//     slack: { channel: "#ops", token: $env.SLACK_TOKEN }
const slack: Channel = {
  kind: "slack",
  check(person) {
    if (!person.config.channel?.startsWith("#")) throw new Error("channel must start with #");
  },
  async ask(person, request, ctx) {
    await postToSlack(person.config, request.question, { signal: ctx.signal });
    return Defer; // the answer comes back later, through resume
  },
};

// Any one of:
const desk = await agent("desk.agent.yaml");
desk.channel(slack);                                              // a plugin object
desk.channel("slack", async (person, request) => "approve");      // kind + ask, no check
const desk2 = await agent("desk.agent.yaml", { channels: [slack] }); // up front: checks now
```

- `ask(person, request, ctx)` follows the other callbacks' rules: sync or async, the same
  `AskRequest` a person handler gets, and `ctx` last. Return the answer, or `Defer` once
  the question is delivered and the answer will come through `resume`. A throw fails the
  step.
- `person` is `{ name, channel, config }`: the name in the `ask:` block, the kind, and the
  config as written with `$env` resolved (it may hold secrets). `http: <url>` arrives as
  `{ url }`.
- `check(person)` is optional and synchronous (a returned Promise is an error). It runs
  once per person of the kind when the agent is sealed. A throw rejects the person: the
  seal fails with `AgentError` code `Config`, `ask.oncall.slack: <message>`.
- `kind` is an identifier. Registering a kind again replaces the earlier plugin, and an
  `http` plugin replaces the built-in channel; `pause` and `cli` cannot be replaced (a
  `TypeError`). A `person(name, fn)` handler still wins over the person's channel.

A plugin package (`npm i agenz-slack`) just exports such an object, or a factory that
returns one (`slack({ token })`).

**Errors.** A tool, handler or person handler that throws or rejects fails the step with
kind `host`. The model behind a custom gateway that throws gives a gateway error, read like
an HTTP failure: `err.status` (or `err.statusCode`) and `err.retryAfterMs` pick the class,
and an error without a status counts as a connection error, which the model's `retries`
retry. API misuse rejects with `AgentError` (or the `LoadError`/`RegistrationError`
subclasses) carrying a `code`: an input that is not text or a context that is not an object
is `InvalidInput`; registering something that is not a function is a `TypeError`.

**Registration (D-20).** `agent(file)` loads and validates the file. Callbacks registered
later with `tool`/`handler`/`person`/`llm`/`channel` are checked when the agent is sealed: on
the first `run`/`stream`/`resume`, or when you call `check()`. If you pass `tools`,
`handlers`, `people`, `llms` or `channels` to `agent(file, {...})`, it seals and checks right
away. After sealing, registering more callbacks throws `AgentError` with code `Sealed`. The
check lists everything missing (`agent.requirements` says what the file needs):
`missingTools`, `missingHandlers`, `missingGateways`, `missingPeople` (people declared `{}`),
`missingChannels` (above), and `unknownPeople`: handlers for names the agent does not
have, most likely a typo.

## Not supported in v1

- `agentSwarm(...)` throws `AgentError` with code `NotImplemented`.
- Custom `CheckpointStore` implementations written in JS: `checkpoints` takes a URI only
  (`memory://`, the default; `sqlite`, meaning `agenz.db`, created if missing; or `sqlite://path`).
- Tool signatures from a function's parameters: JS functions do not expose typed
  parameters, so a tool's description and input schema come from the agent file, or from
  `tool(name, fn, { description, inputSchema })`.
