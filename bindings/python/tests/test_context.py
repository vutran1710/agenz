"""The call context (spec, "Runtime API, bindings and events"): passed as `ctx=` to callbacks that declare
it, and returned by `agenz.current_call()` inside every callback. Cases run over
callback kind x sync/async."""

from __future__ import annotations

import asyncio
import threading
import time
from datetime import datetime, timezone
from typing import Any

import pytest

import agenz
from agenz import CallContext, RegistrationError

from .agents import LLM, MULTI, PARALLEL, SLOW_TIMEOUT
from .conftest import variant

# MULTI runs one callback of each kind: tool t1 (step a), handler h1 (b), the person
# handler for desk (c, `ask: desk`), the custom gateway proxy (d).
KINDS = {"tool": ("t1", "a"), "handler": ("h1", "b"), "person": ("desk", "c"), "llm": ("proxy", "d")}
REPLIES: dict[str, Any] = {"tool": "x", "handler": None, "person": "go", "llm": "done"}
REGISTER = {"tool": "tools", "handler": "handlers", "person": "people", "llm": "llms"}


def _spy(kind: str, with_ctx: bool, seen: list[tuple[Any, Any]]):
    """A callback of `kind` that records (ctx or None, current_call())."""
    reply = REPLIES[kind]
    if kind == "tool":
        if with_ctx:

            def t1(ctx: CallContext) -> Any:
                seen.append((ctx, agenz.current_call()))
                return reply

            return t1

        def t1_plain() -> Any:
            seen.append((None, agenz.current_call()))
            return reply

        return t1_plain
    if with_ctx:

        def one_arg_ctx(arg: Any, ctx: CallContext) -> Any:
            seen.append((ctx, agenz.current_call()))
            return reply

        return one_arg_ctx

    def one_arg(arg: Any) -> Any:
        seen.append((None, _nested_lookup()))
        return reply

    return one_arg


def _nested_lookup() -> CallContext | None:
    """Code the callback calls, far from its signature."""
    return agenz.current_call()


def _multi(write, kind: str, mode: str, with_ctx: bool, seen: list) -> agenz.Agent:
    defaults: dict[str, Any] = {
        "tools": {"t1": lambda: "x"},
        "handlers": {"h1": lambda input, state: None},
        "people": {"desk": lambda req: "go"},
        "llms": {"proxy": lambda request: "done"},
    }
    name, _ = KINDS[kind]
    defaults[REGISTER[kind]] = {name: variant(mode, _spy(kind, with_ctx, seen))}
    return agenz.agent(write("multi", MULTI), **defaults)


def _check(ctx: CallContext, kind: str, run_id: str, started: float) -> None:
    name, step = KINDS[kind]
    assert isinstance(ctx, CallContext)
    assert (ctx.kind, ctx.name, ctx.step, ctx.run_id) == (kind, name, step, run_id)
    assert (ctx.branch, ctx.attempt, ctx.cancelled, ctx.traceparent) == (None, 1, False, None)
    if kind == "person":
        assert ctx.deadline is None  # an ask has a deadline only when it declares one
    else:
        assert isinstance(ctx.deadline, datetime) and ctx.deadline.tzinfo == timezone.utc
        assert ctx.deadline.timestamp() > started
        assert ctx.deadline_ms == round(ctx.deadline.timestamp() * 1000)
    assert ctx.to_dict()["step"] == step
    assert repr(ctx).startswith("CallContext(")


@pytest.mark.parametrize("kind", list(KINDS))
async def test_ctx_parameter(write, mode: str, kind: str) -> None:
    seen: list[tuple[Any, Any]] = []
    a = _multi(write, kind, mode, True, seen)
    started = time.time()
    r = await a.run()
    assert r.status == "completed", r
    ((ctx, current),) = seen
    _check(ctx, kind, r.run_id, started)
    assert current is ctx  # one object, two ways in


@pytest.mark.parametrize("kind", list(KINDS))
async def test_current_call_without_a_ctx_parameter(write, mode: str, kind: str) -> None:
    seen: list[tuple[Any, Any]] = []
    a = _multi(write, kind, mode, False, seen)
    started = time.time()
    assert agenz.current_call() is None
    r = await a.run()
    assert r.status == "completed", r
    ((none, current),) = seen
    assert none is None
    _check(current, kind, r.run_id, started)
    assert agenz.current_call() is None  # nothing leaks into the caller


async def test_parallel_branches_each_see_their_own_call(write, mode: str) -> None:
    seen: list[tuple[str, int | None, int | None]] = []

    def echo(text: str, ctx: CallContext) -> str:
        if mode == "sync" and text != "start":
            time.sleep(0.05)  # both branches in flight at once, on two threads
        current = agenz.current_call()
        assert current is not None
        seen.append((ctx.step, ctx.branch, current.branch))
        return text

    if mode == "async":

        async def echo_async(text: str, ctx: CallContext) -> str:
            if text != "start":
                await asyncio.sleep(0.05)  # both branches suspended here at once
            return echo(text, ctx)

        tool: Any = echo_async
    else:
        tool = echo
    a = agenz.agent(write("par", PARALLEL), tools={"echo": tool})
    events = await a.stream().collect()
    assert events[-1]["result"]["status"] == "completed"
    by_step = {step: (branch, current) for step, branch, current in seen}
    assert by_step["start"] == (None, None)  # before the fork: the main thread
    (a_branch, a_current), (b_branch, b_current) = by_step["a"], by_step["b"]
    assert a_branch == a_current and b_branch == b_current
    assert isinstance(a_branch, int) and isinstance(b_branch, int) and a_branch != b_branch
    # The same ids as the events' `branch`.
    started = {e["step"]: e.get("branch") for e in events if e["type"] == "step_started"}
    assert (started["a"], started["b"]) == (a_branch, b_branch)


async def test_a_sync_callback_can_poll_cancelled(write) -> None:
    """A sync callback cannot be interrupted; `ctx.cancelled` tells it to stop."""
    observed = threading.Event()

    def slow(ctx: CallContext) -> str:
        until = time.monotonic() + 5
        while time.monotonic() < until:
            if ctx.cancelled:
                observed.set()
                return "stopped"
            time.sleep(0.01)
        return "late"

    a = agenz.agent(write("slow", SLOW_TIMEOUT), tools={"slow": slow})
    r = await a.run()
    assert (r.status, r.error.kind) == ("failed", "timeout")
    assert await asyncio.to_thread(observed.wait, 5)


async def test_gateway_attempts_are_counted(write, mode: str) -> None:
    attempts: list[int] = []

    def proxy(request: dict, ctx: CallContext) -> str:
        attempts.append(ctx.attempt)
        if ctx.attempt == 1:
            raise ConnectionError("flaky")
        return "second time lucky"

    src = LLM.replace("retries: 0", "retries: 1")
    a = agenz.agent(write("llm", src), llms={"internal": variant(mode, proxy)})
    r = await a.run("x")
    assert r.status == "completed", r
    assert attempts == [1, 2]


TOOL_CTX = """
name: tool-ctx
types:
  Lookup: { invoice_id: text }
  Clash: { ctx: text }
tools:
  lookup: { input: Lookup }
  clash: { input: Clash }
steps:
  first:
    tool: lookup
    with: { invoice_id: "i-1" }
  second:
    tool: clash
    with: { ctx: "x" }
"""


def _lookup_positional(invoice_id: str, ctx: CallContext) -> dict:
    return {}


def _lookup_keyword_only(invoice_id: str, *, ctx: CallContext) -> dict:
    return {}


def _lookup_ctx_with_default(invoice_id: str, ctx: CallContext | None = None) -> dict:
    return {}


async def _lookup_async(*, ctx: CallContext, invoice_id: str) -> dict:
    return {}


@pytest.mark.parametrize(
    "fn",
    [_lookup_positional, _lookup_keyword_only, _lookup_ctx_with_default, _lookup_async],
    ids=["positional", "keyword-only", "with-default", "async-keyword-only"],
)
def test_ctx_is_not_tool_input(write, fn) -> None:
    a = agenz.agent(write("tool-ctx", TOOL_CTX))
    a.add_tool("lookup", fn)
    a.add_tool("clash", lambda **input: {})  # an input field named `ctx` arrives via **kwargs
    a.check()


@pytest.mark.parametrize(
    "fn",
    [lambda ctx: {}, lambda *, ctx, **rest: {}],
    ids=["named-ctx", "ctx-and-kwargs"],
)
def test_a_ctx_input_field_clashes_with_a_ctx_parameter(write, fn) -> None:
    a = agenz.agent(write("tool-ctx", TOOL_CTX))
    a.add_tool("lookup", _lookup_positional)
    a.add_tool("clash", fn)
    with pytest.raises(RegistrationError) as ei:
        a.check()
    assert ei.value.signature_conflicts == ["clash: input field `ctx` clashes with the call-context parameter `ctx`"]
