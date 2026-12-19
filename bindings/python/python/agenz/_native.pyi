"""Type stubs for `agenz._native`, the compiled module (PyO3).

Callback protocol (what the native layer calls; the `agenz` package adapts app
functions to it):

- Every callback is called on a Tokio blocking-pool thread, inside a copy of the
  `contextvars` context of the coroutine that started the run. If it returns an
  awaitable, that runs as a task on the run's event loop; cancelling the step cancels
  the task.
- tool: `fn(**input)` when the input is a JSON object, else `fn(input)`; returns a
  JSON-compatible value.
- handler: `fn(input, {"state": {...}, "input": str, "context": {...}, "run_id": str})`
  (the step's `with:` value and the run's state view); returns the step's result.
- person: `fn(ask_request_dict)`, for the person `ask_request_dict["to"]`; returns the
  answer, or `Defer()` / `Defer`.
- channel: `ask(person_dict, ask_request_dict)` with `person_dict` = `{"name", "channel",
  "config"}`; returns the answer, or `Defer()` / `Defer`. `check(person_dict)` is called
  synchronously while sealing; raising rejects the person (its message is the error).
- llm: `fn(chat_request_dict)`, for a `type: custom` gateway; returns a `ChatResponse`
  dict (`{"message": {"role", "parts"}, "usage", "finish", "model"}`).
- Every callback runs with its `CallContext` in the `agenz.current_call` contextvar
  (`current_call()`); one registered with `ctx=True` also gets it as `ctx=`.
"""

from collections.abc import Awaitable, Callable
from datetime import datetime
from os import PathLike
from typing import Any, Literal, final

__version__: str
TEST_SUFFIX: str
"""The suffix of test files: `.test.yaml`."""

@final
class Defer:
    """Returned by a person handler or channel plugin to pause the run; the answer
    arrives through `resume`."""

    def __init__(self) -> None: ...

@final
class CallContext:
    """What an app callback is told about its call. Passed as `ctx=` to callbacks that
    declare a `ctx` parameter; `current_call()` returns the same object."""

    @property
    def kind(self) -> Literal["tool", "handler", "person", "llm", "channel"]: ...
    @property
    def name(self) -> str:
        """The registered name of the callback (for a person handler: who is asked; for a
        custom gateway: the gateway; for a channel plugin: its kind)."""
    @property
    def run_id(self) -> str: ...
    @property
    def step(self) -> str: ...
    @property
    def branch(self) -> int | None:
        """Inside parallel branches, the branch's thread id (as in events); else None."""
    @property
    def attempt(self) -> int:
        """The model attempt (1-based) for custom gateways; 1 elsewhere."""
    @property
    def deadline(self) -> datetime | None:
        """When the call must finish (timezone-aware UTC)."""
    @property
    def deadline_ms(self) -> int | None: ...
    @property
    def traceparent(self) -> str | None:
        """W3C `traceparent` of the call's span; None when tracing is off."""
    @property
    def cancelled(self) -> bool:
        """Whether the engine cancelled the call. Long sync callbacks should poll it;
        async callbacks are also cancelled with `task.cancel()`."""
    def to_dict(self) -> dict[str, Any]: ...

def current_call() -> CallContext | None:
    """The context of the app callback running now, or None outside one."""

@final
class NativeAgent:
    def __init__(
        self,
        path: str | PathLike[str],
        *,
        checkpoints: str | Any | None = None,
        env: dict[str, str] | None = None,
        poll_interval: float | None = None,
    ) -> None:
        """Load the agent file, or a folder's `agent.yaml` (raises `LoadError`).
        `checkpoints`: a store URI or an object with `load(run_id)` and
        `save(checkpoint, expected)` (sync or async), optionally `purge(before_ms)` and
        `list(filter)`."""

    @property
    def name(self) -> str: ...
    @property
    def version(self) -> str | None: ...
    @property
    def path(self) -> PathLike[str]: ...
    @property
    def warnings(self) -> list[dict[str, Any]]: ...
    @property
    def requirements(self) -> dict[str, list[str]]:
        """`{tools, handlers, people, gateways}` the app must provide (tools and people
        declared `{}`, `run:` handlers, `type: custom` gateways)."""
    @property
    def people(self) -> list[tuple[str, str]]:
        """`(name, channel kind)` of everyone the agent may ask, in file order."""
    @property
    def sealed(self) -> bool: ...
    def graph(self) -> str: ...
    def register_tool(
        self,
        name: str,
        func: Callable[..., Any],
        *,
        params: list[str] | None = None,
        required: list[str] = ...,
        positional_only: list[str] = ...,
        var_kw: bool = False,
        ctx: bool = False,
        description: str | None = None,
        input_schema: dict[str, Any] | None = None,
    ) -> None:
        """`params` etc. describe the signature (for the registration check and
        `ToolSignature.params`); `params=None` means not introspectable. `ctx`: pass the
        `CallContext` as `ctx=` (and `params` excludes it). `description` and
        `input_schema` go to the model when the agent file gives none."""

    def register_handler(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None: ...
    def register_person(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None:
        """Register a person handler: it answers the questions put to `name` (`user`, or a
        name in the `ask:` block). Another name fails the registration check
        (`unknown_people`)."""

    def register_llm(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None: ...
    def register_channel(
        self,
        kind: str,
        ask: Callable[..., Any],
        check: Callable[[dict[str, Any]], Any] | None = None,
        *,
        ctx: bool = False,
        say: Callable[..., Any] | None = None,
        say_ctx: bool = False,
    ) -> None:
        """Register the channel plugin for `kind` (replacing an earlier one, or the
        built-in `http`); `say` tells a person what a `say:` step says. Raises `ValueError` for a kind that is not an identifier and
        `TypeError` for a coroutine-function `check`."""

    def check(self) -> None:
        """Seal the agent (registration check, channel checks). Raises
        `RegistrationError`, or `ConfigError` when a channel's `check` rejects a person."""

    def run(self, input: str = "", context: dict[str, Any] | None = None) -> Awaitable[dict[str, Any]]:
        """Needs a running event loop. Resolves to the RunResult dict."""

    def resume(
        self, run_id: str, answers: dict[str, Any], *, allow_upgrade: bool = False
    ) -> Awaitable[dict[str, Any]]: ...
    def stream(self, input: str = "", context: dict[str, Any] | None = None) -> EventStream:
        """Needs a running event loop."""

    def stream_resume(self, run_id: str, answers: dict[str, Any], *, allow_upgrade: bool = False) -> EventStream: ...
    def cancel(self, run_id: str) -> Awaitable[dict[str, Any] | None]: ...
    def get(self, run_id: str) -> Awaitable[dict[str, Any] | None]: ...
    def wait(self, run_id: str, timeout: float | None = None) -> Awaitable[dict[str, Any] | None]: ...

@final
class EventStream:
    @property
    def run_id(self) -> str: ...
    def next(self) -> Awaitable[dict[str, Any] | None]:
        """The next event dict, or None after `run_ended`. Cancelling the awaiting task
        cancels the run."""

    def cancel(self) -> None: ...

def run_tests(paths: list[str | PathLike[str]], jobs: int = 8) -> list[dict[str, Any]]:
    """Run `*.test.yaml` files and invalid-agent fixtures under `paths`.

    Returns `{name, file, outcome: "passed"|"failed"|"skipped", failures, duration_ms}`
    per case. Blocks (releases the GIL); do not call from inside an event loop.
    """

def discover_tests(paths: list[str | PathLike[str]]) -> list[tuple[str, str]]:
    """The cases `run_tests` would run under `paths`: `(kind, path)` with kind `"test"`
    (a `*.test.yaml` file) or `"invalid"` (an agent file with `# expect:` lines)."""

class AgentError(Exception): ...

class LoadError(AgentError):
    diagnostics: list[dict[str, Any]]

class RegistrationError(AgentError):
    agent: str
    missing_tools: list[str]
    """Tools declared `{}` that the app does not provide."""
    missing_handlers: list[str]
    """`run:` handlers the app does not provide."""
    missing_gateways: list[str]
    """`type: custom` gateways the app does not provide."""
    missing_people: list[str]
    """People declared `{}` with no person handler."""
    missing_channels: list[str]
    """People whose channel kind has no plugin registered and whom nothing else answers,
    as `"<name> (<kind>)"`, e.g. `"oncall (slack)"`."""
    unknown_people: list[str]
    """Names the app answers for that the agent's `ask:` block does not declare (and
    that are not `user`): most likely typos."""
    signature_conflicts: list[str]
    """Tool functions that cannot take the input their `input:` type describes."""

class ConfigError(AgentError): ...

class InvalidAnswerError(AgentError):
    key: str

class RunNotFoundError(AgentError):
    run_id: str

class NotPausedError(AgentError):
    run_id: str
    status: str

class IncompatibleCheckpointError(AgentError): ...
class CheckpointStoreError(AgentError): ...
