"""App callbacks with real Python functions: tools, `run:` handlers and custom gateways.
Behaviour shared by sync and async callbacks runs once per kind (`mode`)."""

from __future__ import annotations

import asyncio
import contextvars
import threading
import time
from typing import Any

import pytest

import agenz
from agenz import StateView

from .agents import ECHO_JSON, HANDLER, HANDLERS, LLM, LLM_TOOLS, PARALLEL, TOOLS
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
    r = await a.run("inv-1")
    assert r.status == "completed", r
    assert r.output == {"invoice": {"amount": 40, "status": "paid"}, "note": "paid:40"}
    assert seen == {"lookup": ("inv-1", False), "annotate": ("paid", 40)}
    assert r.meta.steps == 3 and r.meta.runs == {"invoice": 1, "note": 1, "done": 1}
    assert isinstance(r.run_id, str) and r.agent == "invoice-notes"
    assert r.to_dict()["output"]["note"] == "paid:40"
    assert r.to_dict()["meta"]["runs"] == {"invoice": 1, "note": 1, "done": 1}


def test_run_sync(write) -> None:
    a = agenz.agent(
        write("tools", TOOLS),
        tools={"lookup_invoice": lambda **kw: {"amount": 1, "status": kw["invoice_id"]}, "annotate": lambda **kw: "n"},
    )
    r = a.run_sync("sync-1")
    assert r.status == "completed" and r.output["invoice"]["status"] == "sync-1"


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

    await a.run("i")
    assert threads["async"] == threading.get_ident()
    assert threads["sync"] != threading.get_ident()


@pytest.mark.parametrize(
    "value",
    [0, -7, 2**53, 1.5, -0.25, True, False, None, "", "héllo ✓", [], [1, "a", None, [2.5]], {}, {"a": {"b": [1, {"c": None}]}}],
    ids=lambda v: f"{type(v).__name__}:{v!r}"[:40],
)
async def test_json_values_round_trip_through_a_tool(write, mode: str, value: Any) -> None:
    received = []

    def echo(value: Any) -> Any:
        received.append(value)
        return value

    a = agenz.agent(write("echo", ECHO_JSON), tools={"echo": variant(mode, echo)})
    r = await a.run(context={"value": value})
    assert r.status == "completed", r
    assert received == [value] and type(received[0]) is type(value)
    assert r.output == value and type(r.output) is type(value)


# (what `lookup_invoice` raises or returns, the error kind, the step that fails, a part
#  of the message). Tool results are untyped: a result missing what a later step reads
#  fails that step.
BAD_RESULTS = [
    (ValueError("db down"), "host", "invoice", "ValueError: db down"),
    (KeyError("k"), "host", "invoice", "KeyError: 'k'"),
    ({"amount": object()}, "host", "invoice", "not JSON"),
    ({"amount": 1}, "eval", "note", "status"),
]


@pytest.mark.parametrize(
    ("returned", "kind", "step", "message"), BAD_RESULTS, ids=["raises", "raises-keyerror", "not-json", "missing-field"]
)
async def test_bad_tool_results_fail_the_run(
    write, mode: str, returned: Any, kind: str, step: str, message: str
) -> None:
    def lookup_invoice(invoice_id: str, include_lines: bool) -> Any:
        if isinstance(returned, BaseException):
            raise returned
        return returned

    a = agenz.agent(
        write("tools", TOOLS),
        tools={"lookup_invoice": variant(mode, lookup_invoice), "annotate": lambda status, amount: status},
    )
    r = await a.run("i")
    assert r.status == "failed"
    assert r.error is not None
    assert (r.error.kind, r.error.step) == (kind, step)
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
    r = await a.run("via-coro")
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
    await a.run("i")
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
            if text != "start":
                enter()
                await asyncio.sleep(0.25)
                leave()
            return text

    else:

        def echo(text: str) -> str:
            if text != "start":
                enter()
                time.sleep(0.25)  # blocks a worker thread, not the event loop
                leave()
            return text

    a = agenz.agent(write("par", PARALLEL), tools={"echo": echo})
    t0 = time.monotonic()
    r = await a.run()
    assert r.status == "completed", r
    assert r.output == ["from a", "from b"]
    assert peak == 2
    assert time.monotonic() - t0 < 0.48  # one after the other would take >= 0.5


# -- `run:` handlers ---------------------------------------------------------------------


async def test_handlers_get_their_input_and_a_state_view(write, mode: str) -> None:
    calls: list[tuple[Any, StateView]] = []

    def load_account(input: dict, state: StateView) -> dict:
        calls.append((input, state))
        return {"id": input["user_id"], "plan": "gold"}

    def tag_account(input: dict, state: StateView) -> list[str]:
        calls.append((input, state))
        return [input["plan"], state["account"]["id"]]

    a = agenz.agent(write("handlers", HANDLERS))
    a.handler("load_account")(variant(mode, load_account))
    a.handler(variant(mode, tag_account))  # bare decorator form: the function's name
    r = await a.run("load it", context={"user_id": "c1"})
    assert r.status == "completed", r
    # The handler's return value is the step's result.
    assert r.output == {"account": {"id": "c1", "plan": "gold"}, "tags": ["gold", "c1"]}
    (in1, first), (in2, second) = calls
    assert (in1, in2) == ({"user_id": "c1"}, {"plan": "gold"})
    assert isinstance(first, StateView)
    assert first.input == "load it" and first.context == {"user_id": "c1"}
    assert first.run_id == r.run_id
    assert "account" not in first and dict(first.state) == {}
    assert second["account"] == {"id": "c1", "plan": "gold"}
    assert second.get("missing") is None and set(second) == {"account"} and len(second) == 1
    with pytest.raises(TypeError):
        second["x"] = 1  # type: ignore[index]


HANDLER_SHAPES = [
    (lambda: "none", "none"),
    (lambda input: input["text"].upper(), "HI"),
    (lambda input, state: [input["text"], state.input], ["hi", "hi"]),
    (lambda input, state, ctx: ctx.kind, "handler"),
    (lambda input, *, ctx: ctx.name, "compute"),
]


@pytest.mark.parametrize(
    ("fn", "output"), HANDLER_SHAPES, ids=["no-params", "input", "input-and-state", "ctx", "input-and-ctx"]
)
async def test_handler_signatures(write, mode: str, fn: Any, output: Any) -> None:
    a = agenz.agent(write("handler", HANDLER), handlers={"compute": variant(mode, fn)})
    r = await a.run("hi")
    assert r.status == "completed", r
    assert r.output == output


@pytest.mark.parametrize(
    "result",
    [None, {}, [], 42, "text", {"nested": {"list": [1, None]}}],
    ids=["none", "empty-dict", "empty-list", "number", "text", "nested"],
)
async def test_any_json_handler_result_is_the_step_result(write, mode: str, result: Any) -> None:
    a = agenz.agent(write("handler", HANDLER), handlers={"compute": variant(mode, lambda input, state: result)})
    r = await a.run("x")
    assert r.status == "completed", r
    assert r.output == result


@pytest.mark.parametrize(
    ("failure", "message"),
    [(RuntimeError("boom"), "RuntimeError: boom"), (object(), "not JSON")],
    ids=["raises", "not-json"],
)
async def test_handler_failures_fail_the_step(write, mode: str, failure: Any, message: str) -> None:
    def compute(input: Any, state: StateView) -> Any:
        if isinstance(failure, BaseException):
            raise failure
        return failure

    a = agenz.agent(write("handler", HANDLER), handlers={"compute": variant(mode, compute)})
    r = await a.run("x")
    assert r.status == "failed"
    assert (r.error.kind, r.error.step) == ("host", "only")
    assert message in r.error.message


# -- custom gateways ---------------------------------------------------------------------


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
async def test_custom_gateway_reply_shapes(write, mode: str, reply: Any, text: str) -> None:
    requests: list[dict] = []

    def proxy(request: dict) -> Any:
        requests.append(request)
        return reply

    a = agenz.agent(write("llm", LLM))
    a.llm("internal")(variant(mode, proxy))
    r = await a.run("hi?")
    assert r.status == "completed", r
    assert r.output == text
    (req,) = requests
    assert req["model"] == "proxy-1"
    assert req["messages"][-1]["role"] == "user"
    assert req["messages"][-1]["parts"][0]["text"] == "hi?"


@pytest.mark.parametrize(
    ("reply", "confidence"),
    [("Done.\nconfidence: 0.7", 0.7), ("Done.", 0.5)],
    ids=["rated", "unrated"],
)
async def test_output_meta(write, reply: str, confidence: float) -> None:
    # The model rates its answer on a last line, which never reaches the output.
    a = agenz.agent(write("llm", LLM), llms={"internal": lambda r: reply})
    r = await a.run("hi")
    assert r.status == "completed", r
    assert r.output == "Done."
    assert r.output_meta == agenz.Meta(confidence=confidence)
    assert r.to_dict()["output_meta"] == {"confidence": confidence}


async def test_custom_gateway_usage(write) -> None:
    a = agenz.agent(
        write("llm", LLM),
        llms={"internal": lambda r: {"text": "x", "usage": {"input_tokens": 7, "output_tokens": 3}}},
    )
    r = await a.run("hi")
    assert (r.meta.usage.input_tokens, r.meta.usage.output_tokens) == (7, 3)


async def test_custom_gateway_with_tool_rounds(write, mode: str) -> None:
    looked_up = []

    def lookup_order(order_id: str) -> dict:
        looked_up.append(order_id)
        return {"status": "shipped"}

    def proxy(request: dict) -> Any:
        assert request["tools"][0]["name"] == "lookup_order"
        # The first turn: the rating instruction (system) and the user's message.
        if request["messages"][-1]["role"] == "user":
            return {"tool_calls": [{"id": "c1", "name": "lookup_order", "arguments": {"order_id": "A-1"}}]}
        result = request["messages"][-1]["parts"][0]
        assert result["type"] == "tool_result" and result["content"] == {"status": "shipped"}
        return "It shipped."

    a = agenz.agent(
        write("llm-tools", LLM_TOOLS),
        tools={"lookup_order": variant(mode, lookup_order)},
        llms={"internal": variant(mode, proxy)},
    )
    r = await a.run("A-1")
    assert r.status == "completed", r
    assert r.output == "It shipped."
    assert looked_up == ["A-1"]


# What the model is told about a tool: the file's `description:` and `input:` win, and
# what the app registers fills whichever the file leaves out.
TOOL_FILE_PARTS = {
    "nothing": "",
    "description": "\n    description: Find an order",
    "input": "\n    input: OrderQuery",
    "both": "\n    description: Find an order\n    input: OrderQuery",
}
FILE_SCHEMA = {
    "type": "object",
    "properties": {"order_id": {"type": "string"}},
    "required": ["order_id"],
    "additionalProperties": False,
}
CODE_SCHEMA = {"type": "object", "properties": {"id": {"type": "integer"}}}
# With neither, the schema comes from the function's parameters (`lambda order_id: ...`).
INFERRED = {"type": "object", "properties": {"order_id": {}}, "required": ["order_id"], "additionalProperties": False}


@pytest.mark.parametrize(
    ("in_file", "in_code", "description", "schema"),
    [
        ("nothing", {}, None, INFERRED),
        ("nothing", {"description": "From the app", "input_schema": CODE_SCHEMA}, "From the app", CODE_SCHEMA),
        ("description", {"description": "From the app", "input_schema": CODE_SCHEMA}, "Find an order", CODE_SCHEMA),
        ("input", {"description": "From the app", "input_schema": CODE_SCHEMA}, "From the app", FILE_SCHEMA),
        ("both", {"description": "From the app", "input_schema": CODE_SCHEMA}, "Find an order", FILE_SCHEMA),
    ],
    ids=["neither", "code-only", "file-description", "file-input", "file-both"],
)
async def test_the_model_sees_the_tool_described_by_the_file_then_the_app(
    write, in_file: str, in_code: dict[str, Any], description: str | None, schema: dict[str, Any]
) -> None:
    src = LLM_TOOLS.replace("  lookup_order:\n    input: OrderQuery", "  lookup_order:" + TOOL_FILE_PARTS[in_file])
    if in_file == "nothing":
        src = src.replace("  lookup_order:", "  lookup_order: {}")
    seen: list[dict[str, Any]] = []

    def proxy(request: dict) -> str:
        seen.extend(request["tools"])
        return "ok"

    # Registered after loading: callbacks passed to `agent()` are checked at once.
    a = agenz.agent(write("tool-spec", src))
    a.llm("internal")(proxy)
    a.tool("lookup_order", **in_code)(lambda order_id: {})
    r = await a.run("A-1")
    assert r.status == "completed", r
    (tool,) = seen
    assert tool["name"] == "lookup_order"
    assert tool.get("description") == description
    assert tool["input_schema"] == schema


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
async def test_custom_gateway_failures_map_to_gateway_errors(
    write, mode: str, failure: Any, kind: str, message: str
) -> None:
    def proxy(request: dict) -> Any:
        if isinstance(failure, BaseException):
            raise failure
        return failure

    a = agenz.agent(write("llm", LLM), llms={"internal": variant(mode, proxy)})
    r = await a.run("x")
    assert r.status == "failed"
    assert r.error.kind == kind
    assert message in r.error.message
