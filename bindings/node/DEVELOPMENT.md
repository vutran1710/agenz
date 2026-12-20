# Developing the Node.js binding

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
