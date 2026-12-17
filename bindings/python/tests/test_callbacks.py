"""Host callbacks with real Python functions: tools, custom steps and custom model
adapters. Behaviour shared by sync and async callbacks runs once per kind (`mode`)."""

from __future__ import annotations

import asyncio
import contextvars
import threading
import time
from typing import Any

import pytest

import agenz
from agenz import StateView

from .agents import CUSTOM, ECHO_JSON, LLM, LLM_TOOLS, PARALLEL, TOOLS
from .conftest import variant

# -- tools -------------------------------------------------------------------------------


async def test_tools_get_their_input_as_kwargs(write, mode: str) -> None:
    a = agenz.agent(write("tools", TOOLS))
    seen: dict[str, Any] = {}

    def lookup_invoice(invoice_id: str, include_lines: bool) -> dict:
        seen["lookup"] = (invoice_id, include_lines)
        return {"amount": 40, "status": "paid"}

    def annotate(status: str, amount: float) -> str:
        seen["annotate"] = (status, amount)
        return f"{status}:{amount}"

    a.tool("lookup_invoice")(variant(mode, lookup_invoice))
    a.tool(variant(mode, annotate))  # bare decorator form: the function's name
    r = await a.run(invoice_id="inv-1")
    assert r.status == "completed", r
    assert r.output == {"invoice": {"amount": 40, "status": "paid"}, "note": "paid:40"}
    assert seen == {"lookup": ("inv-1", False), "annotate": ("paid", 40)}
    assert r.meta.steps == 2 and r.meta.visits == {"fetch": 1, "note": 1}
    assert isinstance(r.run_id, str) and r.agent == "invoice-notes"
    assert r.to_dict()["output"]["note"] == "paid:40"


async def test_where_callbacks_run(write) -> None:
    """Async callbacks run on the caller's event loop; sync ones on a worker thread."""
    a = agenz.agent(write("tools", TOOLS))
    threads: dict[str, int] = {}

    @a.tool("lookup_invoice")
    async def lookup(invoice_id: str, include_lines: bool) -> dict:
        threads["async"] = threading.get_ident()
        return {"amount": 1, "status": "ok"}

    @a.tool("annotate")
    def annotate(status: str, amount: float) -> str:
        threads["sync"] = threading.get_ident()
        return status

    await a.run(invoice_id="i")
    assert threads["async"] == threading.get_ident()
    assert threads["sync"] != threading.get_ident()


@pytest.mark.parametrize(
    ("given", "kwargs", "expected"),
    [
        ({"invoice_id": "x"}, {}, "x"),
        (None, {"invoice_id": "y"}, "y"),
        ({"invoice_id": "x"}, {"invoice_id": "z"}, "z"),
    ],
    ids=["mapping", "kwargs", "kwargs-override-mapping"],
)
async def test_run_inputs(write, given: dict | None, kwargs: dict, expected: str) -> None:
    a = agenz.agent(
        write("tools", TOOLS),
        tools={
            "lookup_invoice": lambda **kw: {"amount": 1, "status": kw["invoice_id"]},
            "annotate": lambda status, amount: status,
        },
    )
    r = await a.run(given, **kwargs)
    assert r.output["note"] == expected


@pytest.mark.parametrize(
    "value",
    [0, -7, 2**53, 1.5, -0.25, True, False, "", "héllo ✓", [], [1, "a", None, [2.5]], {}, {"a": {"b": [1, {"c": None}]}}],
    ids=lambda v: f"{type(v).__name__}:{v!r}"[:40],
)
async def test_json_values_round_trip_through_a_tool(write, mode: str, value: Any) -> None:
    received = []

    def echo(value: Any) -> Any:
        received.append(value)
        return value

    a = agenz.agent(write("echo", ECHO_JSON), tools={"echo": variant(mode, echo)})
    r = await a.run(value=value)
    assert r.status == "completed", r
    assert received == [value] and type(received[0]) is type(value)
    out = r.output["value"]
    assert out == value and type(out) is type(value)


@pytest.mark.parametrize(
    ("returned", "kind", "message"),
    [
        (ValueError("db down"), "host", "ValueError: db down"),
        (KeyError("k"), "host", "KeyError: 'k'"),
        ({"amount": "lots"}, "invalid_output", "amount"),
        ({"amount": object()}, "host", "not JSON"),
    ],
    ids=["raises", "raises-keyerror", "wrong-type", "not-json"],
)
async def test_bad_tool_results_fail_the_run(write, mode: str, returned: Any, kind: str, message: str) -> None:
    def lookup_invoice(invoice_id: str, include_lines: bool) -> Any:
        if isinstance(returned, BaseException):
            raise returned
        return returned

    a = agenz.agent(
        write("tools", TOOLS),
        tools={"lookup_invoice": variant(mode, lookup_invoice), "annotate": lambda status, amount: status},
    )
    r = await a.run(invoice_id="i")
    assert r.status == "failed"
    assert r.error is not None
    assert (r.error.kind, r.error.step) == (kind, "fetch")
    assert message in r.error.message


async def test_sync_function_returning_a_coroutine_is_awaited(write) -> None:
    async def impl(invoice_id: str) -> dict:
        await asyncio.sleep(0)
        return {"amount": 2, "status": invoice_id}

    a = agenz.agent(
        write("tools", TOOLS),
        tools={
            "lookup_invoice": lambda invoice_id, include_lines: impl(invoice_id),
            "annotate": lambda status, amount: status,
        },
    )
    r = await a.run(invoice_id="via-coro")
    assert r.output["note"] == "via-coro"


async def test_callbacks_see_the_callers_contextvars(write, mode: str) -> None:
    var: contextvars.ContextVar[str] = contextvars.ContextVar("tenant", default="none")
    seen = []

    def lookup(invoice_id: str, include_lines: bool) -> dict:
        seen.append(var.get())
        var.set("changed by the tool")  # must not leak into the caller or other callbacks
        return {"amount": 1, "status": "ok"}

    def annotate(status: str, amount: float) -> str:
        seen.append(var.get())
        return status

    a = agenz.agent(
        write("tools", TOOLS), tools={"lookup_invoice": variant(mode, lookup), "annotate": variant(mode, annotate)}
    )
    var.set("acme")
    await a.run(invoice_id="i")
    assert seen == ["acme", "acme"]
    assert var.get() == "acme"


async def test_parallel_branches_run_callbacks_concurrently(write, mode: str) -> None:
    lock = threading.Lock()
    active = peak = 0

    def enter() -> None:
        nonlocal active, peak
        with lock:
            active += 1
            peak = max(peak, active)

    def leave() -> None:
        nonlocal active
        with lock:
            active -= 1

    if mode == "async":

        async def echo(text: str) -> str:
            enter()
            await asyncio.sleep(0.25)
            leave()
            return text

    else:

        def echo(text: str) -> str:
            enter()
            time.sleep(0.25)  # blocks a worker thread, not the event loop
            leave()
            return text

    a = agenz.agent(write("par", PARALLEL), tools={"echo": echo})
    t0 = time.monotonic()
    r = await a.run()
    assert r.status == "completed", r
    assert r.output == {"results": ["from a", "from b"]}
    assert peak == 2
    assert time.monotonic() - t0 < 0.48  # one after the other would take >= 0.5


# -- custom steps ------------------------------------------------------------------------


async def test_handlers_read_a_state_view_and_write_fields(write, mode: str) -> None:
    views: list[StateView] = []

    def load_customer(state: StateView) -> dict:
        views.append(state)
        return {"customer": {"id": state["customer_id"], "tier": "gold"}, "loads": 1}

    def flag_customer(state: StateView) -> list[dict]:
        views.append(state)
        # list-of-writes form; `flags` is a set, `loads` a sum
        return [{"field": "flags", "value": state["customer"]["tier"]}, {"field": "loads", "value": 2}]

    a = agenz.agent(write("custom", CUSTOM))
    a.step("load_customer")(variant(mode, load_customer))
    a.handler("flag_customer")(variant(mode, flag_customer))
    r = await a.run(customer_id="c1")
    assert r.status == "completed", r
    assert r.output == {"customer": {"id": "c1", "tier": "gold"}, "flags": ["gold"], "loads": 3}
    first, second = views
    assert isinstance(first, StateView)
    assert first["customer_id"] == "c1"
    assert first.input == {"customer_id": "c1"} and "customer" not in first.state
    assert first.run_id == r.run_id
    # state first, then inputs
    assert second["customer"] == {"id": "c1", "tier": "gold"}
    assert "customer_id" in second and second.get("missing") is None
    assert set(second) >= {"customer", "customer_id"}
    with pytest.raises(TypeError):
        second["x"] = 1  # type: ignore[index]


@pytest.mark.parametrize(
    ("writes", "ok"),
    [
        (None, True),
        ({}, True),
        ([], True),
        ({"loads": 5}, True),
        ({"nope": 1}, False),
        ({"loads": "five"}, False),
        (42, False),
    ],
    ids=["none", "empty-dict", "empty-list", "dict", "undeclared-field", "wrong-type", "not-a-patch"],
)
async def test_handler_patch_shapes(write, mode: str, writes: Any, ok: bool) -> None:
    a = agenz.agent(
        write("custom", CUSTOM),
        handlers={
            "load_customer": variant(mode, lambda s: {"customer": {"id": "c", "tier": "t"}}),
            "flag_customer": variant(mode, lambda s: writes),
        },
    )
    r = await a.run(customer_id="c1")
    if ok:
        assert r.status == "completed", r
    else:
        assert r.status == "failed"
        assert r.error.step == "annotate"


# -- custom model adapter ----------------------------------------------------------------


@pytest.mark.parametrize(
    ("reply", "text"),
    [
        ("Hello there", "Hello there"),
        ({"text": "Hi"}, "Hi"),
        ({"message": "Hey"}, "Hey"),
        ({"message": {"role": "assistant", "content": "Yo"}}, "Yo"),
        (
            {"message": {"role": "assistant", "parts": [{"type": "text", "text": "Full"}]}, "finish": "stop"},
            "Full",
        ),
    ],
    ids=["str", "text", "message-str", "message-content", "full-shape"],
)
async def test_custom_adapter_reply_shapes(write, mode: str, reply: Any, text: str) -> None:
    requests: list[dict] = []

    def proxy(request: dict) -> Any:
        requests.append(request)
        return reply

    a = agenz.agent(write("llm", LLM))
    a.llm("company_llm_proxy")(variant(mode, proxy))
    r = await a.run(q="hi?")
    assert r.status == "completed", r
    assert r.output == {"result": text}
    (req,) = requests
    assert req["model"] == "proxy-1"
    assert req["messages"][-1]["role"] == "user"
    assert req["messages"][-1]["parts"][0]["text"] == "hi?"


async def test_custom_adapter_usage(write) -> None:
    a = agenz.agent(
        write("llm", LLM),
        llms={"company_llm_proxy": lambda r: {"text": "x", "usage": {"input_tokens": 7, "output_tokens": 3}}},
    )
    r = await a.run(q="hi")
    assert (r.meta.usage.input_tokens, r.meta.usage.output_tokens) == (7, 3)


async def test_custom_adapter_with_tool_rounds(write, mode: str) -> None:
    looked_up = []

    def lookup_order(order_id: str) -> dict:
        looked_up.append(order_id)
        return {"status": "shipped"}

    def proxy(request: dict) -> Any:
        assert request["tools"][0]["name"] == "lookup_order"
        if len(request["messages"]) == 1:
            return {"tool_calls": [{"id": "c1", "name": "lookup_order", "arguments": {"order_id": "A-1"}}]}
        result = request["messages"][-1]["parts"][0]
        assert result["type"] == "tool_result" and result["content"] == {"status": "shipped"}
        return "It shipped."

    a = agenz.agent(
        write("llm-tools", LLM_TOOLS),
        tools={"lookup_order": variant(mode, lookup_order)},
        llms={"company_llm_proxy": variant(mode, proxy)},
    )
    r = await a.run(order_id="A-1")
    assert r.status == "completed", r
    assert r.output == {"reply": "It shipped."}
    assert looked_up == ["A-1"]


class _Status(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__(f"HTTP {status_code}")
        self.status_code = status_code


@pytest.mark.parametrize(
    ("failure", "kind", "message"),
    [
        (ValueError("bad config"), "gateway", "server error 500: ValueError: bad config"),
        (_Status(401), "gateway", "request rejected 401"),
        (_Status(503), "gateway", "server error 503"),
        (TimeoutError(), "timeout", "timed out"),
        (ConnectionError("refused"), "gateway", "connection error: ConnectionError: refused"),
        (42, "gateway", "server error 500: TypeError"),  # not a reply at all
    ],
    ids=["exception", "status-401", "status-503", "timeout", "connection", "bad-reply"],
)
async def test_custom_adapter_failures_map_to_gateway_errors(
    write, mode: str, failure: Any, kind: str, message: str
) -> None:
    def proxy(request: dict) -> Any:
        if isinstance(failure, BaseException):
            raise failure
        return failure

    a = agenz.agent(write("llm", LLM), llms={"company_llm_proxy": variant(mode, proxy)})
    r = await a.run(q="x")
    assert r.status == "failed"
    assert r.error.kind == kind
    assert message in r.error.message
