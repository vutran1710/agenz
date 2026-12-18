"""`agent(...)` and `Agent`: load an agent file, register host callbacks, run it."""

from __future__ import annotations

import asyncio
import os
from collections.abc import Callable, Mapping
from typing import Any, NoReturn, TypeVar, overload

from . import _callbacks, _native
from ._stream import RunStream
from ._types import AskRequest, CheckpointStore, RunResult, StateView

__all__ = ["Agent", "agent", "agent_swarm"]

F = TypeVar("F", bound=Callable[..., Any])

Inputs = Mapping[str, Any]


def _inputs(input: Inputs | None, kwargs: dict[str, Any]) -> dict[str, Any]:
    if input is not None and not isinstance(input, Mapping):
        raise TypeError(f"run input must be a mapping of input name -> value, not {type(input).__name__}")
    data = dict(input or {})
    data.update(kwargs)
    return data


def _no_running_loop(what: str) -> None:
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return
    raise RuntimeError(f"{what}() cannot be called from a running event loop; await the async method instead")


def _result(d: Mapping[str, Any] | None) -> RunResult | None:
    return None if d is None else RunResult._from_dict(d)


class Agent:
    """A loaded agent. Create it with `agent(...)`.

    Register callbacks with the decorators (`tool`, `step`, `ask`, `llm`) before the
    first run: the registration check runs when the agent is sealed, on the first
    `run`/`stream`/`resume` or on `check()` (D-20). Registering after that raises.
    """

    def __init__(self, native: _native.NativeAgent) -> None:
        self._native = native

    # -- introspection -------------------------------------------------------------

    @property
    def name(self) -> str:
        return self._native.name

    @property
    def version(self) -> str | None:
        return self._native.version

    @property
    def path(self) -> str:
        return os.fspath(self._native.path)

    @property
    def warnings(self) -> list[dict[str, Any]]:
        """Load warnings (diagnostics dicts: code, level, message, path, span)."""
        return self._native.warnings

    @property
    def requirements(self) -> dict[str, list[str]]:
        """What the agent needs from the host (`tools`, `handlers`, `adapters`), and the
        people it declares under `humans:` (`humans`), whom the host may answer for."""
        return self._native.requirements

    @property
    def sealed(self) -> bool:
        return self._native.sealed

    def __repr__(self) -> str:
        return f"Agent(name={self.name!r}, path={self.path!r}, sealed={self.sealed})"

    # -- registration ----------------------------------------------------------------

    # Every callback may also declare a parameter named `ctx` to receive the call's
    # `CallContext`; `agenz.current_call()` returns the same object.

    def add_tool(self, name: str, fn: Callable[..., Any]) -> None:
        """Register a tool. Its input object is passed as keyword arguments."""
        sig = _callbacks.tool_signature(fn)
        if sig is None:
            self._native.register_tool(name, fn, ctx=_callbacks.takes_ctx(fn))
        else:
            self._native.register_tool(name, fn, **sig)

    def add_handler(self, name: str, fn: Callable[..., Any]) -> None:
        """Register a `custom` step handler: `fn(state[, ctx]) -> {field: value}`."""
        self._native.register_handler(name, _callbacks.handler(fn), ctx=_callbacks.takes_ctx(fn))

    def add_ask(self, name: str, fn: Callable[..., Any]) -> None:
        """Register an ask handler for `name`: `fn(request[, ctx]) -> answer | Defer()`. See `ask`."""
        self._native.register_ask(name, _callbacks.ask(fn), ctx=_callbacks.takes_ctx(fn))

    def add_llm(self, name: str, fn: Callable[..., Any]) -> None:
        """Register a custom adapter (`adapter: custom`, `handler: <name>`): `fn(request[, ctx])`."""
        self._native.register_llm(name, _callbacks.llm(fn), ctx=_callbacks.takes_ctx(fn))

    def _decorator(self, add: Callable[[str, Any], None], name: str | Callable[..., Any] | None) -> Any:
        if callable(name):
            add(name.__name__, name)
            return name

        def register(fn: F) -> F:
            add(name or fn.__name__, fn)
            return fn

        return register

    @overload
    def tool(self, name: F, /) -> F: ...
    @overload
    def tool(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def tool(self, name: Any = None, /) -> Any:
        """Decorator: register a tool (`@agent.tool("lookup_invoice")`; the name defaults
        to the function's). Sync functions run on a worker thread, async ones on the
        event loop that started the run."""
        return self._decorator(self.add_tool, name)

    @overload
    def step(self, name: F, /) -> F: ...
    @overload
    def step(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def step(self, name: Any = None, /) -> Any:
        """Decorator: register a `custom` step handler. It receives a read-only
        `StateView` and returns `{field: value}` writes (or a list of `{field, value}`,
        or None for no writes)."""
        return self._decorator(self.add_handler, name)

    handler = step

    @overload
    def ask(self, name: F, /) -> F: ...
    @overload
    def ask(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def ask(self, name: Any = None, /) -> Any:
        """Decorator: register an ask handler. It answers the asks to `name`, a person
        declared under `humans:` (asked with `ask:<name>(...)`), or `"caller"` for a plain
        `ask(...)`. It receives an `AskRequest` and returns the answer now, or `Defer()` to
        pause the run until `resume`.

        An ask handler takes precedence over the person's channel in the agent file
        (`humans.<name>.http`, ...). Without either, the run pauses. Registering a name the
        agent does not declare (other than `caller`) fails the registration check
        (`RegistrationError.unknown_humans`)."""
        return self._decorator(self.add_ask, name)

    @overload
    def llm(self, name: F, /) -> F: ...
    @overload
    def llm(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def llm(self, name: Any = None, /) -> Any:
        """Decorator: register a custom model adapter. It receives the request dict
        (`model`, `messages`, `tools`, `response_format`, `params`, `stream`) and returns
        the reply text, `{"text", "tool_calls", "usage"}`, or a full response dict."""
        return self._decorator(self.add_llm, name)

    def check(self) -> None:
        """Seal the agent now: raise `RegistrationError` listing everything missing."""
        self._native.check()

    # -- running -------------------------------------------------------------------

    async def run(self, input: Inputs | None = None, /, **inputs: Any) -> RunResult:
        """Run the agent until it completes, pauses, fails or stops.

        Inputs are keyword arguments, a mapping, or both (keywords win). Cancelling the
        awaiting task cancels the run (it ends `stopped`, `stopped_by="cancelled"`).
        """
        return RunResult._from_dict(await self._native.run(_inputs(input, inputs)))

    def run_sync(self, input: Inputs | None = None, /, **inputs: Any) -> RunResult:
        """`run` for scripts: runs on a fresh event loop (not from inside one)."""
        _no_running_loop("run_sync")
        return asyncio.run(self.run(input, **inputs))

    def stream(self, input: Inputs | None = None, /, **inputs: Any) -> RunStream:
        """Run and iterate over the events (`async for ev in agent.stream(...)`)."""
        data = _inputs(input, inputs)
        return RunStream(lambda: self._native.stream(data))

    async def resume(self, run_id: str, answers: Mapping[str, Any], *, allow_upgrade: bool = False) -> RunResult:
        """Answer pending asks (by ask key) and continue a paused run.

        Raises `InvalidAnswerError` (the run stays paused), `NotPausedError` or
        `RunNotFoundError`.
        """
        return RunResult._from_dict(
            await self._native.resume(run_id, dict(answers), allow_upgrade=allow_upgrade)
        )

    def resume_sync(self, run_id: str, answers: Mapping[str, Any], *, allow_upgrade: bool = False) -> RunResult:
        """`resume` for scripts: runs on a fresh event loop (not from inside one)."""
        _no_running_loop("resume_sync")
        return asyncio.run(self.resume(run_id, answers, allow_upgrade=allow_upgrade))

    def stream_resume(self, run_id: str, answers: Mapping[str, Any], *, allow_upgrade: bool = False) -> RunStream:
        """`resume`, streaming the continued run's events."""
        data = dict(answers)
        return RunStream(lambda: self._native.stream_resume(run_id, data, allow_upgrade=allow_upgrade))

    async def cancel(self, run_id: str) -> RunResult | None:
        """Cancel a run executing in this process, or a paused run in the store."""
        return _result(await self._native.cancel(run_id))

    async def get(self, run_id: str) -> RunResult | None:
        """The latest stored result of a run (from any process), or None if unknown."""
        return _result(await self._native.get(run_id))

    async def wait(self, run_id: str, timeout: float | None = None) -> RunResult | None:
        """Wait until the run is terminal and return its result. After `timeout`
        seconds, return the latest result even if not terminal. None if unknown."""
        return _result(await self._native.wait(run_id, timeout))


def agent(
    path: str | os.PathLike[str],
    *,
    checkpoints: str | CheckpointStore | None = None,
    env: Mapping[str, str] | None = None,
    tools: Mapping[str, Callable[..., Any]] | None = None,
    handlers: Mapping[str, Callable[[StateView], Any]] | None = None,
    humans: Mapping[str, Callable[[AskRequest], Any]] | None = None,
    llms: Mapping[str, Callable[[dict[str, Any]], Any]] | None = None,
    poll_interval: float | None = None,
) -> Agent:
    """Load an agent file.

    - `checkpoints`: a store URI (`"memory"`, `"sqlite:///abs/runs.db"`,
      `"sqlite://rel/runs.db"`) or an object implementing `CheckpointStore`; default:
      the file's `checkpoints` block (memory if none).
    - `env`: the variables `$env.X` reads (only these; default: the process environment).
    - `tools`, `handlers`, `humans`, `llms`: register callbacks up front (`humans`: ask
      handlers by the name of the person asked, `"caller"` or a name under `humans:`);
      when any is given the registration check runs immediately.
    - `poll_interval`: how often `wait` polls the store, in seconds (default 0.5).

    Raises `LoadError` (with `diagnostics`) when the file does not load.
    """
    native = _native.NativeAgent(
        os.fspath(path),
        checkpoints=checkpoints,
        env=dict(env) if env is not None else None,
        poll_interval=poll_interval,
    )
    a = Agent(native)
    for name, fn in (tools or {}).items():
        a.add_tool(name, fn)
    for name, h in (handlers or {}).items():
        a.add_handler(name, h)
    for name, k in (humans or {}).items():
        a.add_ask(name, k)
    for name, m in (llms or {}).items():
        a.add_llm(name, m)
    if any(x is not None for x in (tools, handlers, humans, llms)):
        a.check()
    return a


def agent_swarm(*args: Any, **kwargs: Any) -> NoReturn:
    """Reserved for v2."""
    raise NotImplementedError("agent_swarm is not implemented in Agenz v1")
