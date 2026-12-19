"""`agent(...)` and `Agent`: load an agent file, register the app's callbacks, run it."""

from __future__ import annotations

import asyncio
import os
from collections.abc import Callable, Iterable, Mapping
from typing import Any, NoReturn, TypeVar, overload

from . import _callbacks, _native
from ._stream import RunStream
from ._types import AskRequest, Channel, CheckpointStore, Person, RunResult

__all__ = ["Agent", "agent", "agent_swarm"]

F = TypeVar("F", bound=Callable[..., Any])

Context = Mapping[str, Any]


def _text(input: Any) -> str:
    if not isinstance(input, str):
        raise TypeError(f"the run input is text (`$input`), not {type(input).__name__}; pass facts as context=")
    return input


def _context(context: Context | None) -> dict[str, Any] | None:
    if context is None:
        return None
    if not isinstance(context, Mapping):
        raise TypeError(f"context must be a mapping (`$context`), not {type(context).__name__}")
    return dict(context)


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

    Register callbacks with the decorators (`tool`, `handler`, `person`, `llm`,
    `channel`) before the first run: the registration check runs when the agent is
    sealed, on the first `run`/`stream`/`resume` or on `check()` (D-20). Registering after
    that raises.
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
        """What the app must provide, in file order: `tools` and `people` declared `{}`,
        `run:` `handlers`, and `type: custom` `gateways`."""
        return self._native.requirements

    @property
    def people(self) -> dict[str, str]:
        """Everyone the agent may ask (the `ask:` block, or the implicit `user`), by
        channel kind: `app` (`{}`), `pause`, `cli`, `http` or a plugin kind."""
        return dict(self._native.people)

    @property
    def sealed(self) -> bool:
        return self._native.sealed

    def graph(self) -> str:
        """The agent's flow as a Mermaid flowchart (`flowchart TD ...`): steps, cases and
        joins."""
        return self._native.graph()

    def __repr__(self) -> str:
        return f"Agent(name={self.name!r}, path={self.path!r}, sealed={self.sealed})"

    # -- registration ----------------------------------------------------------------

    # Every callback may also declare a parameter named `ctx` to receive the call's
    # `CallContext`; `agenz.current_call()` returns the same object.

    def add_tool(
        self,
        name: str,
        fn: Callable[..., Any],
        *,
        description: str | None = None,
        input_schema: Mapping[str, Any] | None = None,
    ) -> None:
        """Register a tool the agent file declares `{}`. Its input object is passed as
        keyword arguments. The tool's `ToolSignature` gets the parameter names,
        `description` (default: the docstring) and `input_schema` (default: a JSON Schema
        built from the type hints): what the model is told where the file gives no
        `description` or `input:`."""
        info = _callbacks.tool_signature(fn)
        if description is not None:
            info["description"] = description
        if input_schema is not None:
            if not isinstance(input_schema, Mapping):
                raise TypeError(f"tool `{name}`: input_schema must be a JSON Schema object (a mapping)")
            info["input_schema"] = dict(input_schema)
        if "params" not in info:
            info["ctx"] = _callbacks.takes_ctx(fn)
        self._native.register_tool(name, fn, **info)

    def add_handler(self, name: str, fn: Callable[..., Any]) -> None:
        """Register a `run:` handler: `fn(input, state[, ctx])` returns the step's result."""
        self._native.register_handler(name, _callbacks.handler(fn), ctx=_callbacks.takes_ctx(fn))

    def add_person(self, name: str, fn: Callable[..., Any]) -> None:
        """Answer the questions put to `name`: `fn(request[, ctx]) -> answer | Defer()`.
        See `person`."""
        self._native.register_person(name, _callbacks.person(fn), ctx=_callbacks.takes_ctx(fn))

    def add_llm(self, name: str, fn: Callable[..., Any]) -> None:
        """Register the model behind the `type: custom` gateway `name`: `fn(request[, ctx])`."""
        self._native.register_llm(name, _callbacks.llm(fn), ctx=_callbacks.takes_ctx(fn))

    @overload
    def add_channel(self, plugin: Channel, /) -> None: ...
    @overload
    def add_channel(
        self,
        kind: str,
        ask: Callable[..., Any],
        /,
        *,
        check: Callable[[Person], Any] | None = None,
        say: Callable[..., Any] | None = None,
    ) -> None: ...
    def add_channel(
        self,
        plugin: Any,
        ask: Callable[..., Any] | None = None,
        /,
        *,
        check: Callable[[Person], Any] | None = None,
        say: Callable[..., Any] | None = None,
    ) -> None:
        """Register a channel plugin: an object with `kind`, `ask(person, request)` and
        optionally `check(person)` and `say(person, request)` (see `Channel`), or
        `add_channel(kind, ask, check=None, say=None)`. It replaces an earlier plugin of
        the same kind (or the built-in `http`).

        Raises `TypeError` for an `async` `check` (it runs when the agent is sealed),
        `ValueError` for a kind that is not an identifier."""
        kind: Any
        if isinstance(plugin, str):
            kind, fn = plugin, ask
            if fn is None:
                raise TypeError("add_channel(kind, ask): `ask` is required")
        else:
            if ask is not None or check is not None or say is not None:
                raise TypeError("add_channel(plugin) takes the plugin alone: its `kind`, `ask`, `check` and `say`")
            kind, fn = getattr(plugin, "kind", None), getattr(plugin, "ask", None)
            if not isinstance(kind, str):
                raise TypeError(f"a channel plugin needs a `kind` string: {plugin!r}")
            check = getattr(plugin, "check", None)
            say = getattr(plugin, "say", None)
        if not callable(fn):
            raise TypeError(f"channel `{kind}`: `ask` must be callable")
        if check is not None and not callable(check):
            raise TypeError(f"channel `{kind}`: `check` must be callable")
        if say is not None and not callable(say):
            raise TypeError(f"channel `{kind}`: `say` must be callable")
        self._native.register_channel(
            kind,
            _callbacks.channel(fn),
            None if check is None else _callbacks.channel_check(kind, check),
            ctx=_callbacks.takes_ctx(fn),
            say=None if say is None else _callbacks.channel_say(say),
            say_ctx=say is not None and _callbacks.takes_ctx(say),
        )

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
    def tool(
        self,
        name: str | None = None,
        /,
        *,
        description: str | None = None,
        input_schema: Mapping[str, Any] | None = None,
    ) -> Callable[[F], F]: ...
    def tool(
        self,
        name: Any = None,
        /,
        *,
        description: str | None = None,
        input_schema: Mapping[str, Any] | None = None,
    ) -> Any:
        """Decorator: register a tool the agent file declares `{}`
        (`@agent.tool("send_email")`; the name defaults to the function's). Its docstring
        becomes the tool's description and its type hints its input schema, unless
        `description=` / `input_schema=` are given (see `add_tool`). Sync functions run on
        a worker thread, async ones on the event loop that started the run."""

        def add(n: str, fn: Callable[..., Any]) -> None:
            self.add_tool(n, fn, description=description, input_schema=input_schema)

        return self._decorator(add, name)

    @overload
    def handler(self, name: F, /) -> F: ...
    @overload
    def handler(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def handler(self, name: Any = None, /) -> Any:
        """Decorator: register a `run:` handler. It gets the step's `with:` value and a
        read-only `StateView` of the run (`fn(input, state)`; or `fn(input)`), and returns
        the step's result, saved like any step's."""
        return self._decorator(self.add_handler, name)

    @overload
    def person(self, name: F, /) -> F: ...
    @overload
    def person(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def person(self, name: Any = None, /) -> Any:
        """Decorator: answer the questions put to `name`, a person in the agent's `ask:`
        block, or `"user"` when it has none. It gets an `AskRequest` and returns the
        answer now, or `Defer()` to pause the run until `resume`.

        It wins over the person's channel (`ask.<name>.http`, a plugin kind, ...). A
        person declared `{}` needs one; without a handler or a channel the run pauses.
        Registering a name the agent does not declare (other than `user`) fails the
        registration check (`RegistrationError.unknown_people`)."""
        return self._decorator(self.add_person, name)

    @overload
    def llm(self, name: F, /) -> F: ...
    @overload
    def llm(self, name: str | None = None, /) -> Callable[[F], F]: ...
    def llm(self, name: Any = None, /) -> Any:
        """Decorator: the model behind a `type: custom` gateway, by the gateway's name. It
        gets the request dict (`model`, `messages`, `tools`, `response_format`, `params`,
        `stream`) and returns the reply text, `{"text", "tool_calls", "usage"}`, or a full
        response dict."""
        return self._decorator(self.add_llm, name)

    @overload
    def channel(self, kind: F, /) -> F: ...
    @overload
    def channel(
        self,
        kind: str | None = None,
        /,
        *,
        check: Callable[[Person], Any] | None = None,
        say: Callable[..., Any] | None = None,
    ) -> Callable[[F], F]: ...
    def channel(
        self,
        kind: Any = None,
        /,
        *,
        check: Callable[[Person], Any] | None = None,
        say: Callable[..., Any] | None = None,
    ) -> Any:
        """Decorator: register a channel plugin inline (`@agent.channel("slack",
        check=check_slack)`; the kind defaults to the function's name). The function is its
        `ask(person, request[, ctx])`: it puts the question to a `Person` declared with
        `ask.<name>.<kind>` and returns the answer, or `Defer()` once it is delivered.
        `check(person)`, synchronous, runs once per such person when the agent is sealed
        and raises to reject their config; `say(person, request[, ctx])` tells them what a
        `say:` step says. See `Channel`."""
        if callable(kind):
            self.add_channel(kind.__name__, kind)
            return kind

        def register(fn: F) -> F:
            self.add_channel(kind or fn.__name__, fn, check=check, say=say)
            return fn

        return register

    def check(self) -> None:
        """Seal the agent now: raise `RegistrationError` listing everything missing, or
        `ConfigError` when a channel plugin's `check` rejects a person's config."""
        self._native.check()

    # -- running -------------------------------------------------------------------

    async def run(self, input: str = "", /, *, context: Context | None = None) -> RunResult:
        """Run the agent on `input` (`$input`) with `context` (`$context`: facts the app
        knows, such as a customer id) until it completes, pauses, fails or stops.

        Cancelling the awaiting task cancels the run (it ends `stopped`,
        `stopped_by="cancelled"`).
        """
        return RunResult._from_dict(await self._native.run(_text(input), _context(context)))

    def run_sync(self, input: str = "", /, *, context: Context | None = None) -> RunResult:
        """`run` for scripts: runs on a fresh event loop (not from inside one)."""
        _no_running_loop("run_sync")
        return asyncio.run(self.run(input, context=context))

    def stream(self, input: str = "", /, *, context: Context | None = None) -> RunStream:
        """Run and iterate over the events (`async for ev in agent.stream(...)`)."""
        text, ctx = _text(input), _context(context)
        return RunStream(lambda: self._native.stream(text, ctx))

    async def resume(self, run_id: str, answers: Mapping[str, Any], *, allow_upgrade: bool = False) -> RunResult:
        """Answer open questions (by ask key) and continue a paused run.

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
    handlers: Mapping[str, Callable[..., Any]] | None = None,
    people: Mapping[str, Callable[[AskRequest], Any]] | None = None,
    llms: Mapping[str, Callable[[dict[str, Any]], Any]] | None = None,
    channels: Iterable[Channel] | None = None,
    poll_interval: float | None = None,
) -> Agent:
    """Load an agent file (`*.agent.yaml`, or a folder's `agent.yaml`).

    - `checkpoints`: a store URI (`"memory"`, `"sqlite"`, `"sqlite:///abs/runs.db"`,
      `"sqlite://rel/runs.db"`) or an object implementing `CheckpointStore`; default:
      the file's `checkpoints` block (memory if none).
    - `env`: the variables `$env.X` reads (only these; default: the process environment).
    - `tools`, `handlers`, `people`, `llms`: register callbacks up front (`people`:
      person handlers by name, a name in the `ask:` block, or `"user"` when the file has
      no `ask:` block; `llms`: custom gateways by name); when any is given the
      registration check runs immediately.
    - `channels`: channel plugins (see `Channel`), registered up front like the above.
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
    for name, p in (people or {}).items():
        a.add_person(name, p)
    for name, m in (llms or {}).items():
        a.add_llm(name, m)
    for plugin in channels or ():
        a.add_channel(plugin)
    if any(x is not None for x in (tools, handlers, people, llms, channels)):
        a.check()
    return a


def agent_swarm(*args: Any, **kwargs: Any) -> NoReturn:
    """Reserved for v2."""
    raise NotImplementedError("agent_swarm is not implemented in Agenz v1")
