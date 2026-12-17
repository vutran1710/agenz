"""Streaming, cancellation, checkpoints, get/wait and the sync twins."""

from __future__ import annotations

import asyncio
import copy
import threading
import time
from pathlib import Path
from typing import Any

import pytest

import agenz
from agenz import Defer, RunNotFoundError

from .agents import CUSTOM, REFUND, SLOW, SLOW_TIMEOUT, TOOLS
from .conftest import variant


def _slow_agent(write, src: str = SLOW) -> tuple[agenz.Agent, dict[str, asyncio.Event]]:
    a = agenz.agent(write("slow", src))
    ev = {"started": asyncio.Event(), "cancelled": asyncio.Event()}

    @a.tool("slow")
    async def slow() -> str:
        ev["started"].set()
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            ev["cancelled"].set()
            raise
        return "late"

    return a, ev


# -- cancellation ------------------------------------------------------------------------


async def test_cancelling_the_awaiting_task_cancels_the_run_and_the_callback(write) -> None:
    a, ev = _slow_agent(write)
    task = asyncio.create_task(a.run())
    await asyncio.wait_for(ev["started"].wait(), 5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    # The engine cancelled the step, which cancelled the in-flight coroutine.
    await asyncio.wait_for(ev["cancelled"].wait(), 5)


async def test_cancelling_a_streaming_task_stops_the_run(write) -> None:
    a, ev = _slow_agent(write)
    s = a.stream()
    seen: list[dict] = []

    async def consume() -> None:
        async for e in s:
            seen.append(e)

    task = asyncio.create_task(consume())
    await asyncio.wait_for(ev["started"].wait(), 5)
    run_id = s.run_id
    assert run_id is not None
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    await asyncio.wait_for(ev["cancelled"].wait(), 5)
    r = await a.wait(run_id, timeout=5)
    assert r is not None
    assert r.status == "stopped"
    assert r.meta.stopped_by == "cancelled"
    assert r.partial == {}
    assert seen[0]["type"] == "run_started"


async def test_agent_cancel_stops_a_running_run(write) -> None:
    a, ev = _slow_agent(write)
    s = a.stream()
    events = asyncio.create_task(s.collect())
    await asyncio.wait_for(ev["started"].wait(), 5)
    r = await a.cancel(s.run_id)
    assert r is not None and r.status == "stopped" and r.meta.stopped_by == "cancelled"
    got = await asyncio.wait_for(events, 5)
    assert got[-1]["type"] == "run_ended"
    assert s.result is not None and s.result.status == "stopped"
    assert ev["cancelled"].is_set()


async def test_a_step_timeout_cancels_an_async_callback(write) -> None:
    a, ev = _slow_agent(write, SLOW_TIMEOUT)
    r = await asyncio.wait_for(a.run(), 10)
    assert r.status == "failed"
    assert r.error.kind == "timeout"
    assert r.meta.stopped_by == "timeout:wait"
    await asyncio.wait_for(ev["cancelled"].wait(), 5)


async def test_a_step_timeout_abandons_a_sync_callback(write) -> None:
    """A sync callback cannot be interrupted: the step times out on schedule and the
    thread's late result is discarded."""
    done = threading.Event()

    def slow() -> str:
        time.sleep(1.0)
        done.set()
        return "late"

    a = agenz.agent(write("slow", SLOW_TIMEOUT), tools={"slow": slow})
    t0 = time.monotonic()
    r = await a.run()
    assert time.monotonic() - t0 < 0.9
    assert (r.status, r.error.kind) == ("failed", "timeout")
    assert not done.is_set()


async def test_cancel_a_paused_run(write) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r"}},
        hooks={"desk": lambda r: Defer()},
    )
    r = await a.run(order_id="o", amount=1)
    assert r.status == "paused"
    c = await a.cancel(r.run_id)
    assert c is not None and c.status == "stopped" and c.meta.stopped_by == "cancelled"


# -- streaming ---------------------------------------------------------------------------


async def test_stream_event_order(write) -> None:
    a = agenz.agent(write("custom", CUSTOM))
    a.add_handler("load_customer", lambda s: {"customer": {"id": s["customer_id"], "tier": "gold"}})
    a.add_handler("flag_customer", lambda s: {"flags": ["vip"]})
    s = a.stream(customer_id="c1")
    assert s.run_id is None  # starts on first iteration
    events = [e async for e in s]
    types = [e["type"] for e in events]
    assert types == [
        "run_started",
        "step_started",
        "state_updated",
        "step_ended",
        "step_started",
        "state_updated",
        "step_ended",
        "run_ended",
    ]
    assert [e["seq"] for e in events] == sorted(e["seq"] for e in events)
    assert all(e["run_id"] == s.run_id for e in events)
    assert events[1]["step"] == "load"
    assert events[2]["field"] == "customer" and events[2]["value"] == {"id": "c1", "tier": "gold"}
    end = events[-1]["result"]
    assert end["status"] == "completed"
    assert s.result is not None and s.result.output["flags"] == ["vip"]
    # Iterating again yields nothing.
    assert [e async for e in s] == []


async def test_stream_tool_events_and_pauses(write) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r1"}},
        hooks={"desk": lambda r: Defer()},
    )
    events = [e async for e in a.stream(order_id="o", amount=3)]
    types = [e["type"] for e in events]
    assert "ask_pending" in types and types[-1] == "run_ended"
    paused = events[-1]["result"]
    assert paused["status"] == "paused"
    run_id = paused["run_id"]
    pending = next(e for e in events if e["type"] == "ask_pending")
    assert pending["request"]["key"] == "review.on.ask"

    s = a.stream_resume(run_id, {"review.on.ask": "Approve"})
    events = await s.collect()
    types = [e["type"] for e in events]
    assert "tool_called" in types
    called = next(e for e in events if e["type"] == "tool_called")
    assert called["tool"] == "issue_refund" and called["input"] == {"order_id": "o", "amount": 3}
    assert s.result is not None and s.result.output == {"status": "refunded", "refunded": 3}


async def test_stream_resume_with_a_bad_answer_raises(write) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r1"}},
        hooks={"desk": lambda r: Defer()},
    )
    r = await a.run(order_id="o", amount=3)
    with pytest.raises(agenz.InvalidAnswerError):
        await a.stream_resume(r.run_id, {"review.on.ask": "Nope"}).collect()


# -- the sync twins ----------------------------------------------------------------------


def test_run_sync(write, mode: str) -> None:
    a = agenz.agent(write("tools", TOOLS))
    a.add_tool("lookup_invoice", variant(mode, lambda invoice_id, include_lines: {"amount": 9, "status": "open"}))
    a.add_tool("annotate", variant(mode, lambda status, amount: f"{status}/{amount}"))
    r = a.run_sync(invoice_id="i-9")
    assert r.status == "completed"
    assert r.output["note"] == "open/9"
    # Each run_sync uses a fresh loop.
    assert a.run_sync({"invoice_id": "i-10"}).status == "completed"


async def test_run_sync_inside_a_loop_raises(write) -> None:
    a = agenz.agent(write("tools", TOOLS), tools={"lookup_invoice": lambda **k: {}, "annotate": lambda **k: ""})
    with pytest.raises(RuntimeError, match="running event loop"):
        a.run_sync(invoice_id="x")


def test_resume_sync(write) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r1"}},
        hooks={"desk": lambda r: Defer()},
    )
    r = a.run_sync(order_id="o", amount=2)
    assert r.status == "paused"
    r2 = a.resume_sync(r.run_id, {"review.on.ask": "Approve"})
    assert r2.output == {"status": "refunded", "refunded": 2}


# -- checkpoints, get and wait -----------------------------------------------------------


def _refund(write, checkpoints: Any) -> agenz.Agent:
    return agenz.agent(
        write("refund", REFUND),
        checkpoints=checkpoints,
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r1"}},
        hooks={"desk": lambda r: Defer()},
    )


async def test_sqlite_checkpoints_resume_in_another_agent(write, tmp_path: Path) -> None:
    uri = f"sqlite://{tmp_path / 'runs.db'}"
    a1 = _refund(write, uri)
    r = await a1.run(order_id="o-7", amount=12)
    assert r.status == "paused"
    del a1

    a2 = _refund(write, uri)
    got = await a2.get(r.run_id)
    assert got is not None and got.status == "paused" and got.pending[0].key == "review.on.ask"
    r2 = await a2.resume(r.run_id, {"review.on.ask": {"Partial": {"amount": 5}}})
    assert r2.status == "completed"

    # A third instance with no callbacks registered can still collect the result.
    collector = agenz.agent(write("refund", REFUND), checkpoints=uri)
    done = await collector.wait(r.run_id, timeout=1)
    assert done is not None and done.output == {"status": "refunded", "refunded": 5}
    assert not collector.sealed


async def test_get_and_wait(write) -> None:
    a = _refund(write, None)
    assert await a.get("0190d8a4-0000-7000-8000-000000000000") is None
    with pytest.raises(ValueError):
        await a.get("not-a-run-id")
    r = await a.run(order_id="o", amount=1)
    # Paused is not terminal: wait returns the latest result once the timeout passes.
    w = await a.wait(r.run_id, timeout=0.05)
    assert w is not None and w.status == "paused"

    async def answer_later() -> None:
        await asyncio.sleep(0.1)
        await a.resume(r.run_id, {"review.on.ask": "Approve"})

    t = asyncio.create_task(answer_later())
    w = await a.wait(r.run_id)  # no timeout: until terminal
    await t
    assert w is not None and w.status == "completed"
    with pytest.raises(RunNotFoundError):
        await a.resume("0190d8a4-0000-7000-8000-000000000000", {"x": 1})


class DictStore:
    """A host checkpoint store (sync methods)."""

    def __init__(self) -> None:
        self.runs: dict[str, dict] = {}
        self.saves = 0

    def load(self, run_id: str) -> dict | None:
        cp = self.runs.get(run_id)
        return copy.deepcopy(cp) if cp else None

    def save(self, checkpoint: dict, expected: int | None) -> bool:
        current = self.runs.get(checkpoint["run_id"])
        if (current["version"] if current else None) != expected:
            return False
        self.runs[checkpoint["run_id"]] = copy.deepcopy(checkpoint)
        self.saves += 1
        return True


class AsyncDictStore(DictStore):
    async def load(self, run_id: str) -> dict | None:  # type: ignore[override]
        await asyncio.sleep(0)
        return super().load(run_id)

    async def save(self, checkpoint: dict, expected: int | None) -> bool:  # type: ignore[override]
        await asyncio.sleep(0)
        return super().save(checkpoint, expected)


@pytest.mark.parametrize("store_cls", [DictStore, AsyncDictStore])
async def test_host_checkpoint_store(write, store_cls: type[DictStore]) -> None:
    store = store_cls()
    a1 = _refund(write, store)
    r = await a1.run(order_id="o", amount=4)
    assert r.status == "paused"
    assert store.saves > 0
    assert store.runs[r.run_id]["status"] == "paused"

    a2 = _refund(write, store)
    got = await a2.get(r.run_id)
    assert got is not None and got.status == "paused"
    r2 = await a2.resume(r.run_id, {"review.on.ask": "Approve"})
    assert r2.status == "completed"
    assert store.runs[r.run_id]["status"] == "completed"


def test_store_object_needs_load_and_save(write) -> None:
    with pytest.raises(TypeError, match="load"):
        agenz.agent(write("refund", REFUND), checkpoints=object())


def test_bad_store_uri_is_a_config_error(write) -> None:
    with pytest.raises(agenz.ConfigError):
        agenz.agent(write("refund", REFUND), checkpoints="redis://nope")


async def test_env_is_only_what_is_given(write) -> None:
    src = """
agenz: 1
name: env-reader
outputs: { region: string }
steps:
  done:
    type: end
    output:
      region: $env.REGION ?? "none"
"""
    a = agenz.agent(write("env", src), env={"REGION": "eu"})
    assert (await a.run()).output == {"region": "eu"}
    b = agenz.agent(write("env2", src), env={})
    assert (await b.run()).output == {"region": "none"}
