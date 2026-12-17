# agenz

Run Agenz agents in-process from Node.js. The core runtime is the Rust facade crate
`agenz`, compiled into a native addon with [napi-rs](https://napi.rs) v3. A small
TypeScript layer on top gives you the API from the spec ("Runtime API, bindings and events").

```sh
npm install agenz
```

Prebuilt addons ship for macOS (arm64, x64), Linux glibc (x64, arm64) and Windows (x64);
npm installs only the one for your platform (`agenz-<platform>`).

```ts
import { agent, Defer } from "agenz";

const support = await agent("support.agenz.yaml", { checkpoints: "sqlite:///runs.db" });
support.tool("lookup_invoice", async ({ invoice_id }, ctx) => db.invoice(invoice_id, { signal: ctx.signal }));
support.step("load_customer", async (state) => ({ customer: await crm.get(state.customer_id) }));
support.human("review_queue", async (req) => { await queue.push(req); return Defer; });

const result = await support.run({ message: "Refund order 42", customer_id: "c1" });
if (result.status === "paused") {
  await support.resume(result.runId, { [result.pending[0].key]: "Approve" });
}

for await (const ev of support.stream({ message: "hi" })) console.log(ev.type);
```

`index.d.ts` holds the complete public types: `RunResult`, `AskRequest`, the `RunEvent` union,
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

- `test/conformance.test.ts`: one test per `conformance/tests/*.agenz-test.yaml` and one
  per `conformance/invalid/*.agenz.yaml` fixture, each titled by its file stem and run
  through the native `runTests`. Fixtures with a `# skip:` header are reported as skipped.
- `test/callbacks.test.ts`: tools (sync, async, failing), custom steps and their write
  shapes, human hooks (each answer shape, answered by the hook and through `resume`, plus
  `Defer`), parallel branches, and custom model adapters.
- `test/runs.test.ts`: every way of cancelling a run or a resume, step timeouts aborting
  `ctx.signal`, `cancel`/`wait` on runs in flight on each store, stream event order,
  `streamResume`, and checkpoints read through `get`/`wait`.
- `test/errors.test.ts`: each error kind mapped to its JS class and `code`, `allowUpgrade`
  through `resume` and `streamResume`, registration (D-20), the built-in hook names
  (D-23), and `env`.

Shared cases are written as `test.each`/`describe.each` tables with `$name` titles.

## Layout

```
Cargo.toml, build.rs      the agenz-node cdylib (depends only on the `agenz` facade)
src/lib.rs                napi exports: completeCall, agentSwarm
src/agent.rs              NativeAgent, CancelToken, options parsing, sealing (D-20)
src/bridge.rs             JsHost: implements agenz::ports::Host by calling into JS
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
engine calls a tool, handler, hook or adapter, `JsHost` posts one JSON message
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

**Errors.** A tool, handler or hook that throws or rejects fails the step with kind
`host`. A custom adapter that throws becomes a gateway error, read like an HTTP failure:
`err.status` (or `err.statusCode`) and `err.retryAfterMs` pick the class, and an error
without a status counts as a connection error, which the model's `retry` policy retries.
API misuse rejects with `AgentError` (or the `LoadError`/`RegistrationError` subclasses)
carrying a `code`.

**Registration (D-20).** `agent(file)` loads and validates the file. Callbacks registered
later with `tool`/`step`/`human`/`llm` are checked when the agent is sealed: on the first
`run`/`stream`/`resume`, or when you call `check()`. If you pass `tools`, `handlers`,
`hooks` or `llms` to `agent(file, {...})`, it seals and checks right away. After sealing,
registering more callbacks throws `AgentError` with code `Sealed`. The built-in hook names
`cli`, `mock`, `defer` and `webhook` are reserved (D-23).

## Not supported in v1

- `agentSwarm(...)` throws `AgentError` with code `NotImplemented`.
- Custom `CheckpointStore` implementations written in JS: `checkpoints` takes a URI only
  (`memory://`, the default, or `sqlite://path`).
- Spec features that rely on reading a function's parameters: JS functions do not expose
  typed parameters, so tool signatures come from the agent file.
