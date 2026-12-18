# agenz (Python binding)

The Python binding of Agenz: load an agent written as YAML, register host callbacks,
and run, stream, resume, cancel and collect runs in-process. The engine is the Rust
facade crate `agenz`, exposed through PyO3 as `agenz._native` and wrapped by the
pure-Python package `agenz` (`python/agenz`).

```sh
pip install agenz
```

One `abi3` wheel per platform covers CPython 3.10 and newer: macOS (arm64, x86_64),
Linux manylinux 2.28 (x86_64, aarch64) and Windows (x64). Elsewhere pip builds from the
source distribution, which needs a Rust toolchain.

```python
from agenz import agent, Defer

support = agent("support.agenz.yaml")   # runs kept in memory; checkpoints="sqlite" to share them

@support.tool("lookup_invoice")
async def lookup_invoice(invoice_id: str) -> dict:      # input object -> keyword args
    return {"amount": 40, "status": "paid"}

@support.step("load_customer")
def load_customer(state) -> dict:                       # read-only Mapping: state, then inputs
    return {"customer": {"id": state["customer_id"], "tier": "gold"}}

@support.ask("caller")                                  # answers a plain `ask(...)`
async def review(req):                                  # AskRequest; req.to == "caller"
    await queue.push(req.run_id, req.key, req.question, req.answer_schema)
    return Defer()                                      # pause; answer via resume()

@support.llm("company_llm_proxy")                       # `adapter: custom` gateways
async def proxy(request: dict):
    return {"text": "...", "usage": {"input_tokens": 10, "output_tokens": 3}}

result = await support.run(message="refund order 123", customer_id="c1")
result.status, result.output, result.pending, result.error, result.meta

async for ev in support.stream(message="..."):          # event dicts; last is run_ended
    ...

await support.resume(result.run_id, {"handle.on.ask": {"Partial": {"amount": 40}}})
await support.cancel(run_id); await support.get(run_id); await support.wait(run_id, timeout=30)
support.run_sync(message="...")                         # scripts only
```

## API

| Call | Notes |
|---|---|
| `agent(path, *, checkpoints=None, env=None, tools=None, handlers=None, humans=None, llms=None, channels=None, poll_interval=None) -> Agent` | Loads the file (raises `LoadError`). `checkpoints`: URI (`memory`, the default; `sqlite`, meaning `agenz.db`, created if missing; `sqlite:///abs.db`; `sqlite://rel.db`) or a `CheckpointStore` object. `env`: the only variables `$env.X` sees (default: `os.environ`). `channels`: channel plugin objects. Passing any of `tools/handlers/humans/llms/channels` registers them and runs the registration check immediately. |
| `@a.tool(name=None)`, `@a.step(name=None)` (alias `handler`), `@a.ask(name=None)`, `@a.llm(name=None)` | Decorators (bare or with a name); `add_tool/add_handler/add_ask/add_llm(name, fn)` without decorating. Sync or `async def`. `ask` registers an ask handler for a person (`"caller"` or a name under `humans:`). |
| `@a.channel(kind=None, *, check=None)`, `a.add_channel(plugin)`, `a.add_channel(kind, ask, *, check=None)` | Register a channel plugin (see "Channel plugins" below). |
| `a.check()` | Seals the agent: raises `RegistrationError` listing every missing tool, handler and adapter, people whose channel kind has no plugin (and no ask handler), people the host answers for that the agent does not declare, and tool signatures that cannot take the contract's input; raises `ConfigError` when a channel's `check` rejects a person's config. Registering after sealing raises `AgentError`. |
| `a.requirements` | `{"tools", "handlers", "adapters"}` the host must provide, and `"humans"`: the people declared under `humans:`. |
| `await a.run(input=None, /, **inputs) -> RunResult` | Seals on first use. Cancelling the awaiting task cancels the run. |
| `a.stream(input=None, /, **inputs) -> RunStream` | `async for ev in ...`; `.run_id`, `.result`, `.cancel()`, `aclose()`, `async with`, `collect()`. |
| `await a.resume(run_id, answers, *, allow_upgrade=False) -> RunResult` | `a.stream_resume(...)` streams it. |
| `await a.cancel(run_id)`, `await a.get(run_id)`, `await a.wait(run_id, timeout=None)` | `RunResult \| None`. Work before sealing (a collector process needs no callbacks). |
| `a.run_sync(...)`, `a.resume_sync(...)` | Run on a fresh event loop; raise `RuntimeError` inside a running loop. |
| `agent_swarm(...)` | Raises `NotImplementedError` (v2). |
| `agenz.run_tests(paths, jobs=8)`, `agenz._native.discover_tests(paths)` | The conformance runner behind `agenz test`. |

Data types (`agenz._types`): `RunResult` (`run_id, agent, status, output, partial,
pending, error, meta`, `to_dict()`), `AskRequest` (`run_id, key, ask_id, step, branch,
to, question, choices, select, min, max, custom, answer_schema, deadline_ms`,
`to_dict()`), `Choice`, `RunMeta`, `Usage`, `RunError` (data, not an exception),
`StateView` (read-only `Mapping`; `.state`, `.input`, `.run_id`), `Person` (`name,
channel, config`), `CheckpointStore` and `Channel` (protocols).

Exceptions, all subclasses of `AgentError`: `LoadError` (`.diagnostics`),
`RegistrationError` (`.missing_tools`, `.missing_handlers`, `.missing_adapters`,
`.missing_channels` (`"oncall (slack)"`), `.unknown_humans`, `.signature_conflicts`),
`ConfigError`,
`InvalidInputError`, `InvalidAnswerError` (`.key`), `RunNotFoundError` (`.run_id`),
`NotPausedError` (`.run_id`, `.status`), `IncompatibleCheckpointError`,
`CheckpointStoreError`. A run that *fails* is not an exception: it returns
`status="failed"` with `error`.

Asks and people: a plain `ask(...)` asks the run's caller; `ask:<name>(...)` asks a
person the agent declares under `humans:`. An ask is answered, in order, by the ask
handler registered for that name (`@a.ask("caller")`, `@a.ask("moderator")`); else by
the person's channel in the agent file, if any; else nobody answers now and the run
pauses (`status="paused"`, the request in `pending`, `.to` naming who is asked) until
`resume`. An ask handler for a name the agent does not declare (other than `caller`)
fails the registration check with `unknown_humans`.

A person's channel is the one key under `humans.<name>`. `http` is built in:
`http: <url>`, or `http: { url, ... }` with options named like Python `requests`
arguments (`method`, `params`, `headers`, `cookies`, `auth`, `timeout`,
`allow_redirects`, `verify`, `cert`, `proxies`) plus `retry`; the `AskRequest` is posted
there and the answer read from `{"answer": ...}` in the response. Other kinds (`slack`,
`telegram`, ...) are channel plugins the host registers (below). A person whose kind has
no plugin needs an ask handler, or the check fails with `missing_channels`.

```python
mod = agent("review.agenz.yaml")          # humans: { moderator: }   ask:moderator("Publish?", Verdict)

@mod.ask("moderator")
def moderator(req):
    return "Approve" if req.question.startswith("Publish") else Defer()
```

### Channel plugins

A channel plugin puts questions to the people declared with `humans.<name>.<kind>` for
its kind, e.g. `oncall: { slack: { channel: "#ops", token: $env.SLACK_TOKEN } }`, asked
with `ask:oncall(...)`. Register one inline with a decorator, or as an object:

```python
desk = agent("desk.agenz.yaml", env={"SLACK_TOKEN": token})

# 1. Inline, with a decorator (the kind defaults to the function's name).
@desk.channel("slack", check=check_slack)
async def slack(person, request):            # or (person, request, ctx)
    await post(person.config["channel"], request.question)
    return Defer()                           # or an answer

# 2. A plugin object: what a plugin package exports, a plain class.
class SlackChannel:
    kind = "slack"
    def __init__(self, client): self.client = client
    def check(self, person): ...             # optional; raise to reject
    async def ask(self, person, request): ...

desk.add_channel(SlackChannel(client))       # or desk.add_channel("slack", ask_fn, check=None)

# 3. Up front, like tools= and humans=.
desk = agent("desk.agenz.yaml", channels=[SlackChannel(client)])
```

- `person` is a `Person`: `name` (under `humans:`), `channel` (the kind) and `config`
  (the config from the file, with `$env.X` filled in; it may hold secrets). `request`
  is the `AskRequest` an ask handler gets.
- `ask` follows the callback rules above: sync or `async def`, an optional `ctx`
  parameter (`CallContext.kind == "channel"`, `.name` is the kind). It returns the answer,
  or `Defer()` once the question is delivered: the run pauses, and the answer comes back
  through `resume` (from a webhook, a chat reply...). A raised exception fails the step.
- `check(person)` is optional and must be synchronous (an `async` one is a `TypeError`
  at registration). It runs once per person of that kind when the agent is sealed
  (`check()` or the first run); raise to reject their config, and sealing raises
  `ConfigError` with your message after `humans.<name>.<kind>: `.
- The kind is an identifier; registering a kind again replaces the earlier plugin, and
  an `http` plugin replaces the built-in channel (its config is then the plugin's to
  check: loading an agent checks no channel config, sealing checks it against the
  plugins registered by then). An ask handler registered for a person (`@desk.ask("oncall")`) still wins over
  their channel.
- A plugin package (`pip install agenz-slack`) is just a class like `SlackChannel`;
  `agenz.Channel` is its `Protocol`.

Call context: every callback can see the call it serves (spec, "Host interface"). Declare
a parameter named `ctx` to receive a `CallContext`, or call `agenz.current_call()`
anywhere inside the callback (it returns the same object, and None outside callbacks):
`kind`, `name`, `run_id`, `step`, `branch`, `attempt` (custom adapters: the model
attempt), `deadline` (aware UTC `datetime` or None), `deadline_ms`, `traceparent`,
`cancelled` (live; long sync callbacks should poll it) and `to_dict()`. `ctx` is never
tool input: the registration check ignores it, and flags a contract input field named
`ctx` on a tool that takes `ctx`.

```python
@support.tool("lookup_invoice")
async def lookup_invoice(invoice_id: str, ctx: CallContext) -> dict:
    headers = {"traceparent": ctx.traceparent} if ctx.traceparent else {}
    ...
```

Callback results: a tool returns JSON-compatible data (checked against its contract); a
handler returns `{field: value}`, `[{"field", "value"}]` or `None`; an ask handler returns the
answer (`"Approve"`, `{"Partial": {"amount": 40}}`, `{"custom": "..."}`,
`["a", "b"]`, `{"picked": [...], "custom": "..."}`) or `Defer()`; a custom adapter
returns a string, `{"text", "tool_calls": [{id, name, arguments}], "usage", "finish"}`
or the full `{"message": {"role", "parts"}, ...}` shape. Exceptions from tools, handlers
and ask handlers fail the step (`HostError::Failed`, message `"<Type>: <text>"`); from an
adapter they become gateway errors (`TimeoutError` → timeout, `ConnectionError` →
connection, an int `status_code`/`status` attribute → that HTTP status, anything else →
500), so the model's `retry` policy applies.

A host `CheckpointStore` implements `load(run_id) -> dict | None` and
`save(checkpoint, expected) -> bool | None` (compare-and-set on `version`; return
`False` on a mismatch), optionally `purge(before_ms)` and `list(filter)`; methods may be
sync or async.

## Threading, the GIL and cancellation

- The binding owns one multi-threaded Tokio runtime per process (`pyo3-async-runtimes`).
  `run`/`resume`/`stream` spawn the run as a Tokio task and hand Python an awaitable;
  nothing holds the GIL while the core awaits.
- Each run binds the asyncio event loop and the `contextvars` context of the coroutine
  that started it. Every callback is called on Tokio's blocking pool, attached to the
  interpreter, inside a copy of that context with `agenz.current_call` set. A sync callback does its work there. If
  the call returns an awaitable, it is scheduled on the run's event loop with
  `asyncio.run_coroutine_threadsafe`; its result comes back through a done-callback, so
  the core waits without the GIL and the loop is never blocked.
- Cancelling the task awaiting `run`/`resume`/`stream` cancels the run's token; the run
  stops at its next await point, ends `stopped` (`stopped_by: "cancelled"`) and is
  saved. When the engine cancels a step (step timeout, run cancellation, a failing
  sibling branch, or it drops the call), the in-flight coroutine is cancelled
  (`task.cancel()`). A sync callback cannot be interrupted: the engine gets `Cancelled`
  at once and the thread's late result is discarded.
- `run_tests` and the sync twins block the calling thread (the GIL is released).
- Do not `fork()` after the runtime has started.

## Build and test

Requires Rust (workspace toolchain), Python ≥ 3.10 and `uv`.

```bash
cd bindings/python
uv venv .venv && source .venv/bin/activate
uv pip install maturin pytest pytest-asyncio
maturin develop                      # builds agenz._native into the venv (editable)
pytest                               # tests/ (asyncio_mode=auto, see pyproject.toml)

# Rust side (from the repository root)
cargo clippy -p agenz-py --all-targets
PYO3_PYTHON=$PWD/bindings/python/.venv/bin/python cargo test -p agenz-py
```

`maturin build --release` produces an abi3 wheel (CPython ≥ 3.10).

Tests:

- `tests/test_conformance.py`: the shared `conformance/` suite through the native runner,
  one pytest case per test file and one per `conformance/invalid` fixture (ids are file
  stems).
- `tests/test_context.py`: `ctx=` and `current_call()` over callback kind x sync/async,
  parallel branches, `cancelled` polling, adapter attempts, `ctx` vs the signature check.
- `tests/test_callbacks.py`, `test_answers.py`: real Python tools, handlers, ask
  handlers and custom adapters, each behaviour run with sync and async callbacks; answer
  shapes and invalid answers, answered immediately and through `resume`.
- `tests/test_humans.py`: who answers an ask (an ask handler, a person's `http` channel
  served by a local HTTP server, or nobody: the run pauses), names the agent does not
  declare, and channel kinds with no plugin.
- `tests/test_channels.py`: channel plugins in Python over every way to register one:
  answering, deferring, raising, `ctx`, `check`, precedence, replacing `http`.
- `tests/test_registration.py`, `test_errors.py`: loading, the registration check, and
  one case per error kind.
- `tests/test_lifecycle.py`: cancellation, streaming, sync twins, sqlite and host
  checkpoint stores, `get`/`wait`.
