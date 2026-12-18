"""Type stubs for `agenz._native`, the compiled module (PyO3).

Callback protocol (what the native layer calls; the `agenz` package adapts user
functions to it):

- Every callback is called on a Tokio blocking-pool thread, inside a copy of the
  `contextvars` context of the coroutine that started the run. If it returns an
  awaitable, that runs as a task on the run's event loop; cancelling the step cancels
  the task.
- tool: `fn(**input)` when the input is a JSON object, else `fn(input)`; returns a
  JSON-compatible value.
- handler: `fn({"state": {...}, "input": {...}, "run_id": str})`; returns
  `{field: value}`, `[{"field", "value"}]` or None.
- ask: `fn(ask_request_dict)`, for the person `ask_request_dict["to"]`; returns the
  answer, or `Defer()` / `Defer`.
- channel: `ask(person_dict, ask_request_dict)` with `person_dict` = `{"name", "channel",
  "config"}`; returns the answer, or `Defer()` / `Defer`. `check(person_dict)` is called
  synchronously while sealing; raising rejects the person (its message is the error).
- llm: `fn(chat_request_dict)`; returns a `ChatResponse` dict
  (`{"message": {"role", "parts"}, "usage", "finish", "model"}`).
- Every callback runs with its `CallContext` in the `agenz.current_call` contextvar
  (`current_call()`); one registered with `ctx=True` also gets it as `ctx=`.
"""

from collections.abc import Awaitable, Callable
from datetime import datetime
from os import PathLike
from typing import Any, Literal, final

__version__: str

@final
class Defer:
    """Returned by an ask handler to pause the run; the answer arrives through `resume`."""

    def __init__(self) -> None: ...

@final
class CallContext:
    """What a host callback is told about its call. Passed as `ctx=` to callbacks that
    declare a `ctx` parameter; `current_call()` returns the same object."""

    @property
    def kind(self) -> Literal["tool", "handler", "ask", "llm", "channel"]: ...
    @property
    def name(self) -> str:
        """The registered name of the callback (for an ask handler: who is asked; for a
        channel plugin: its kind)."""
    @property
    def run_id(self) -> str: ...
    @property
    def step(self) -> str: ...
    @property
    def branch(self) -> int | None:
        """The branch index inside a `parallel` or `map` step."""
    @property
    def attempt(self) -> int:
        """The model attempt (1-based) for custom adapters; 1 elsewhere."""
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
    """The context of the host callback running now, or None outside one."""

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
        """Load the agent file (raises `LoadError`). `checkpoints`: a store URI or an
        object with `load(run_id)` and `save(checkpoint, expected)` (sync or async),
        optionally `purge(before_ms)` and `list(filter)`."""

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
        """`{tools, handlers, adapters}` the host must provide, and `humans`: the names
        declared under `humans:`."""
    @property
    def sealed(self) -> bool: ...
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
    ) -> None:
        """`params` etc. describe the signature (for the registration check and
        `Registry.tools[].params`); `params=None` means not introspectable. `ctx`: pass
        the `CallContext` as `ctx=` (and `params` excludes it)."""

    def register_handler(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None: ...
    def register_ask(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None:
        """Register an ask handler: it answers the asks to `name` (`caller`, or a name
        under `humans:`). Another name fails the registration check (`unknown_humans`)."""

    def register_llm(self, name: str, func: Callable[..., Any], *, ctx: bool = False) -> None: ...
    def register_channel(
        self,
        kind: str,
        ask: Callable[..., Any],
        check: Callable[[dict[str, Any]], Any] | None = None,
        *,
        ctx: bool = False,
    ) -> None:
        """Register the channel plugin for `kind` (replacing an earlier one, or the
        built-in `http`). Raises `ValueError` for a kind that is not an identifier and
        `TypeError` for a coroutine-function `check`."""

    def check(self) -> None:
        """Seal the agent (registration check, channel checks). Raises
        `RegistrationError`, or `ConfigError` when a channel's `check` rejects a person."""

    def run(self, input: dict[str, Any] | None = None) -> Awaitable[dict[str, Any]]:
        """Needs a running event loop. Resolves to the RunResult dict."""

    def resume(
        self, run_id: str, answers: dict[str, Any], *, allow_upgrade: bool = False
    ) -> Awaitable[dict[str, Any]]: ...
    def stream(self, input: dict[str, Any] | None = None) -> EventStream:
        """Needs a running event loop. Raises `InvalidInputError` right away."""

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
    """Run `*.agenz-test.yaml` files and invalid-agent fixtures under `paths`.

    Returns `{name, file, outcome: "passed"|"failed"|"skipped", failures, duration_ms}`
    per case. Blocks (releases the GIL); do not call from inside an event loop.
    """

def discover_tests(paths: list[str | PathLike[str]]) -> list[tuple[str, str]]:
    """The cases `run_tests` would run under `paths`: `(kind, path)` with kind `"test"`
    (a `*.agenz-test.yaml` file) or `"invalid"` (an agent file with `# expect:` lines)."""

class AgentError(Exception): ...

class LoadError(AgentError):
    diagnostics: list[dict[str, Any]]

class RegistrationError(AgentError):
    agent: str
    missing_tools: list[str]
    missing_handlers: list[str]
    missing_adapters: list[str]
    missing_channels: list[str]
    """People whose channel kind has no plugin registered and whom nothing else answers,
    as `"<name> (<kind>)"`, e.g. `"oncall (slack)"`."""
    unknown_humans: list[str]
    """Names the host answers for that the agent does not declare under `humans:` (and
    that are not `caller`): most likely typos."""
    signature_conflicts: list[str]

class ConfigError(AgentError): ...
class InvalidInputError(AgentError): ...

class InvalidAnswerError(AgentError):
    key: str

class RunNotFoundError(AgentError):
    run_id: str

class NotPausedError(AgentError):
    run_id: str
    status: str

class IncompatibleCheckpointError(AgentError): ...
class CheckpointStoreError(AgentError): ...
