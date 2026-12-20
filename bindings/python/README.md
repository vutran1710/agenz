<!-- registry-header: GitHub, PyPI and npm show this block; the docs site drops it -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://vutran1710.github.io/agenz/assets/logo/agenz-logo-white.png">
  <img alt="Agenz" src="https://vutran1710.github.io/agenz/assets/logo/agenz-logo.png" width="220">
</picture>

[![PyPI](https://img.shields.io/pypi/v/agenz.svg)](https://pypi.org/project/agenz/)
[![Python](https://img.shields.io/pypi/pyversions/agenz.svg)](https://pypi.org/project/agenz/)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/vutran1710/agenz/blob/main/LICENSE)

![A refund-desk run: the customer's message, the agent's replies, and the step it is on lit up in the agent's graph](https://vutran1710.github.io/agenz/assets/demo.gif)
<!-- /registry-header -->

# Agenz for Python

Agenz is a **declarative runtime for customer-facing agents**: the support chat, the
refund desk, the booking assistant. Each agent is one YAML file with typed data, every
step and every hand-off to a person, and it runs exactly as written: the model fills in
only what a step asks of it, and every answer is checked against the types you declare.
This package runs those files inside your Python app: load an agent, register your tools
and the people it may ask, then run, stream, resume and cancel runs in-process. The engine
is the Rust crate [`agenz`](https://crates.io/crates/agenz).

Docs and a live demo: <https://vutran1710.github.io/agenz/>. Every field of the agent file:
[the agent file reference](https://vutran1710.github.io/agenz/docs/agent-file.html).
Changes: [CHANGELOG](https://github.com/vutran1710/agenz/blob/main/CHANGELOG.md).

## Install

```sh
pip install agenz
```

One `abi3` wheel per platform covers CPython 3.10 and newer on macOS (arm64, x86_64) and
Linux manylinux 2.28 (x86_64, aarch64). Elsewhere pip builds from the source distribution,
which needs a Rust toolchain.

## Quick start

```python
from agenz import agent, Defer

support = agent("support.agent.yaml")       # runs kept in memory; checkpoints="sqlite" to share them

@support.tool("send_email")                 # a tool the file declares `{}`
async def send_email(to: str, body: str) -> dict:
    """Email the customer."""               # the description the model sees; hints -> input schema
    return {"sent": True}

@support.handler("log_conversation")        # a `run:` step
def log_conversation(input, state):         # its `with:` value and a read-only StateView
    return {"logged": True}                 # the step's result

@support.person("customer")                 # answers `ask: customer` (a person in `ask:`)
async def ask_customer(req):                # AskRequest; req.to == "customer"
    await chat.send(req.run_id, req.question, req.answer_schema)
    return Defer()                          # pause; the answer comes back through resume()

@support.llm("internal")                    # a `type: custom` gateway
async def proxy(request: dict):
    return {"text": "...", "usage": {"input_tokens": 10, "output_tokens": 3}}

result = await support.run("I was charged twice", context={"customer_id": "c1"})
result.status, result.output, result.partial, result.pending, result.error, result.meta

async for ev in support.stream("...", context={...}):   # event dicts; the last is run_ended
    ...

await support.resume(result.run_id, {"refund": "approve"})          # answers by ask key
await support.get(run_id); await support.wait(run_id, timeout=30); await support.cancel(run_id)
support.run_sync("...", context={...})       # scripts only
```

A run takes text (`$run.input`, the first step's `$input`) and a context map (`$context`): facts the app knows, such as
a customer id. There are no declared inputs.

## API

| Call | Notes |
|---|---|
| `agent(path, *, checkpoints=None, env=None, tools=None, handlers=None, people=None, llms=None, channels=None, poll_interval=None) -> Agent` | Loads `*.agent.yaml`, or a folder's `agent.yaml` (raises `LoadError`). `checkpoints`: URI (`memory`, the default; `sqlite`, meaning `agenz.db`, created if missing; `sqlite:///abs.db`; `sqlite://rel.db`) or a `CheckpointStore` object. `env`: the only variables `$env.X` sees (default: `os.environ`); `command` tools still get the process's `PATH` when it has none. `people`: person handlers by name. `channels`: channel plugin objects. Passing any of `tools/handlers/people/llms/channels` registers them and runs the registration check immediately. |
| `@a.tool(name=None, *, description=None, input_schema=None)` | A tool the file declares `{}`. The input object arrives as keyword arguments. The tool's `ToolSignature` gets the parameter names, the docstring as `description` and a JSON Schema built from the type hints as `input_schema` (`str`, `int`, `float`, `bool`, `None`, `list[T]`, `dict[str, T]`, `Optional`/unions, `Literal`, `Enum`, `TypedDict`, dataclasses); the keywords override them. `a.add_tool(name, fn, *, description=None, input_schema=None)` without decorating. |
| `@a.handler(name=None)` | A `run:` handler: `fn(input, state)` (or `fn(input)`, `fn()`), where `input` is the step's `with:` value and `state` a `StateView`. Its return value is the step's result, saved like any step's. `a.add_handler(name, fn)`. |
| `@a.person(name=None)` | Answers the questions put to a person: `"user"` (the implicit person of an agent without an `ask:` block) or a name in `ask:`. `fn(request)` gets an `AskRequest` and returns the answer, or `Defer()` to pause the run. `a.add_person(name, fn)`. |
| `@a.llm(name=None)` | The model behind a `type: custom` gateway, by the gateway's name. `a.add_llm(name, fn)`. |
| `@a.channel(kind=None, *, check=None)`, `a.add_channel(plugin)`, `a.add_channel(kind, ask, *, check=None)` | Register a channel plugin (see "Channel plugins" below). |
| `a.check()` | Seals the agent: raises `RegistrationError` listing every missing tool, handler and custom gateway, people declared `{}` with no handler, people whose channel kind has no plugin (and no handler), people the app answers for that the agent does not declare, and tool functions that cannot take their tool's `input:` type; raises `ConfigError` when a channel's `check` rejects a person's config. Registering after sealing raises `AgentError`. |
| `a.requirements` | `{"tools", "handlers", "people", "gateways"}` the app must provide: tools and people declared `{}`, `run:` handlers, `type: custom` gateways. |
| `a.people` | `{name: channel kind}` of everyone the agent may ask (`app` for `{}`, `pause`, `cli`, `http`, or a plugin kind); `{"user": "pause"}` without an `ask:` block. |
| `a.name`, `a.version`, `a.path`, `a.warnings`, `a.sealed` | |
| `await a.run(input="", /, *, context=None) -> RunResult` | Seals on first use. `input` must be a `str`, `context` a mapping (`TypeError` otherwise). Cancelling the awaiting task cancels the run. |
| `a.stream(input="", /, *, context=None) -> RunStream` | `async for ev in ...`; `.run_id`, `.result`, `.cancel()`, `aclose()`, `async with`, `collect()`. |
| `await a.resume(run_id, answers, *, allow_upgrade=False) -> RunResult` | `answers` by ask key (see `AskRequest.key`). `a.stream_resume(...)` streams it. |
| `await a.cancel(run_id)`, `await a.get(run_id)`, `await a.wait(run_id, timeout=None)` | `RunResult \| None`. Work before sealing (a collector process needs no callbacks). |
| `a.run_sync(...)`, `a.resume_sync(...)` | Run on a fresh event loop; raise `RuntimeError` inside a running loop. |
| `agent_swarm(...)` | Raises `NotImplementedError` (v2). |
| `agenz.run_tests(paths, jobs=8)`, `agenz._native.discover_tests(paths)`, `agenz._native.TEST_SUFFIX` | The test runner behind `agenz test` (the facade's `agenz::testing`): `*.test.yaml` files and invalid-agent fixtures (`# expect:` lines). |

Data types (`agenz._types`): `RunResult` (`run_id, agent, status, output, partial,
pending, error, meta`, `to_dict()`), `RunMeta` (`steps, runs, active_time_ms, usage,
stopped_by`), `AskRequest` (`ask_id, key, run_id, step, to, kind` (`"ask"` or
`"confirm"`), `question, choices, pick, min, max, allow_other, answer_schema, confirm,
deadline_ms`, `to_dict()`), `Confirm` (`tool, input`: the call a confirmation is about),
`Choice`, `Usage`, `RunError` (data, not an exception), `StateView` (a read-only
`Mapping` over the run's state; `.state`, `.input` (the run's text), `.context`,
`.run_id`), `Person` (`name, channel, config`), `CheckpointStore` and `Channel`
(protocols).

Exceptions, all subclasses of `AgentError`: `LoadError` (`.diagnostics`),
`RegistrationError` (`.agent`, `.missing_tools`, `.missing_handlers`,
`.missing_gateways`, `.missing_people`, `.missing_channels` (`"oncall (slack)"`),
`.unknown_people`, `.signature_conflicts`), `ConfigError`, `InvalidAnswerError`
(`.key`), `RunNotFoundError` (`.run_id`), `NotPausedError` (`.run_id`, `.status`),
`IncompatibleCheckpointError`, `CheckpointStoreError`. A run that *fails* is not an
exception: it returns `status="failed"` with `error`.

### People

An agent without an `ask:` block asks the implicit `user` (`ask: user`, or inline
`ask.user("Which draft?", $drafts)`); one with an `ask:` block asks the people it
declares. An ask is answered, in order, by the person handler registered for that name
(`@a.person("user")`, `@a.person("moderator")`); else by the person's channel in the
agent file, if any; else nobody answers now and the run pauses (`status="paused"`, the
request in `pending`, `.to` naming who is asked) until `resume`. A person declared `{}`
needs a handler (`missing_people`); a handler for a name the agent does not declare
(other than `user`) fails the registration check with `unknown_people`.

`resume` answers by key: the step name for an `ask:` step (`refund`), `<step>.<path>`
for an inline ask (`send.with.body`), `<step>.confirm` for a tool's `confirm:`, and
`<key>@<person>` when several people are asked. Answers: the choice (`"approve"`,
`{"partial": {"amount": 40}}` for a choice with fields, `"yes"`/`True` for `yes/no`),
`{"other": "..."}` with `allow_other`, and for `pick: many` a list or
`{"picked": [...], "other": "..."}`.

A person's channel is the one key under `ask.<name>`: `{}` (the app answers), `pause`,
`cli`, `http`, or a plugin kind. `http` is built in: `http: <url>`, or
`http: { url, ... }` with options named like Python `requests` arguments (`method`,
`params`, `headers`, `cookies`, `auth`, `timeout`, `allow_redirects`, `verify`, `cert`,
`proxies`) plus `retry`; the `AskRequest` is posted there and the answer read from
`{"answer": ...}` in the response. Other kinds (`slack`, `telegram`, ...) are channel
plugins the app registers (below). A person whose kind has no plugin needs a person
handler, or the check fails with `missing_channels`.

```python
mod = agent("review.agent.yaml")           # ask: { moderator: pause }   steps: { decide: { ask: moderator, ... } }

@mod.person("moderator")
def moderator(req):
    return "approve" if req.question.startswith("Publish") else Defer()
```

### Channel plugins

A channel plugin puts questions to the people declared with `ask.<name>.<kind>` for its
kind, e.g. `oncall: { slack: { channel: "#ops", token: $env.SLACK_TOKEN } }`, asked with
`ask: oncall`. Register one inline with a decorator, or as an object:

```python
desk = agent("desk.agent.yaml", env={"SLACK_TOKEN": token})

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

# 3. Up front, like tools= and people=.
desk = agent("desk.agent.yaml", channels=[SlackChannel(client)])
```

- `person` is a `Person`: `name` (in `ask:`), `channel` (the kind) and `config` (the
  config from the file, with `$env.X` filled in; it may hold secrets). `request` is the
  `AskRequest` a person handler gets.
- `ask` follows the callback rules above: sync or `async def`, an optional `ctx`
  parameter (`CallContext.kind == "channel"`, `.name` is the kind). It returns the answer,
  or `Defer()` once the question is delivered: the run pauses, and the answer comes back
  through `resume` (from a webhook, a chat reply...). A raised exception fails the step.
- `check(person)` is optional and must be synchronous (an `async` one is a `TypeError`
  at registration). It runs once per person of that kind when the agent is sealed
  (`check()` or the first run); raise to reject their config, and sealing raises
  `ConfigError` with your message after `ask.<name>.<kind>: `.
- The kind is an identifier; registering a kind again replaces the earlier plugin, and
  an `http` plugin replaces the built-in channel (its config is then the plugin's to
  check: loading an agent checks no channel config, sealing checks it against the
  plugins registered by then). A person handler registered for a person
  (`@desk.person("oncall")`) still wins over their channel.
- A plugin package (`pip install agenz-slack`) is just a class like `SlackChannel`;
  `agenz.Channel` is its `Protocol`.

Call context: every callback can see the call it serves (spec, "Runtime API, bindings
and events"). Declare a parameter named `ctx` to receive a `CallContext`, or call
`agenz.current_call()` anywhere inside the callback (it returns the same object, and
None outside callbacks): `kind` (`tool`, `handler`, `person`, `llm`, `channel`), `name`,
`run_id`, `step`, `branch` (inside parallel branches: the branch's id, as in events),
`attempt` (custom gateways: the model attempt), `deadline` (aware UTC `datetime` or
None), `deadline_ms`, `traceparent`, `cancelled` (live; long sync callbacks should poll
it) and `to_dict()`. `ctx` is never tool input: the registration check and the input
schema ignore it, and the check flags an input field named `ctx` on a tool that takes
`ctx`.

```python
@support.tool("lookup_invoice")
async def lookup_invoice(invoice_id: str, ctx: CallContext) -> dict:
    headers = {"traceparent": ctx.traceparent} if ctx.traceparent else {}
    ...
```

Callback results: a tool returns JSON-compatible data (tool results are untyped: a later
step reading a missing field fails that step); a handler returns any JSON-compatible
value, the step's result; a person handler returns the answer or `Defer()`; a custom
gateway returns a string, `{"text", "tool_calls": [{id, name, arguments}], "usage",
"finish"}` or the full `{"message": {"role", "parts"}, ...}` shape. Exceptions from
tools, handlers and person handlers fail the step (`HostError::Failed`, message
`"<Type>: <text>"`); from a custom gateway they become gateway errors (`TimeoutError` →
timeout, `ConnectionError` → connection, an int `status_code`/`status` attribute → that
HTTP status, anything else → 500), so the model's `retries` apply.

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

## Contributing

Building the binding and running its tests: [DEVELOPMENT.md](https://github.com/vutran1710/agenz/blob/main/bindings/python/DEVELOPMENT.md).

## License

Apache-2.0.
