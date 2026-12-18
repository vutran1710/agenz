"""Answers to asks: answering now (an ask handler for the caller) vs deferring and resuming,
every answer shape (D-14), and invalid answers. Answer cases run both ways (`how`) and
with sync and async callbacks (`mode`)."""

from __future__ import annotations

from typing import Any

import pytest

import agenz
from agenz import AskRequest, Defer, InvalidAnswerError, NotPausedError

from .agents import PARALLEL_ASK, REFUND, ask_agent
from .conftest import variant

HOW = ["immediate", "deferred"]


async def _answer(a: agenz.Agent, how: str, key: str, answer: Any, **inputs: Any) -> agenz.RunResult:
    """Run `a` and get `answer` to the ask `key` either from the callback or via resume."""
    r = await a.run(**inputs)
    if how == "deferred":
        assert r.status == "paused", r
        assert [p.key for p in r.pending] == [key]
        r = await a.resume(r.run_id, {key: answer})
    return r


def _caller(how: str, answer: Any, seen: list[AskRequest]):
    def caller(req: AskRequest) -> Any:
        seen.append(req)
        return answer if how == "immediate" else Defer()

    return caller


REFUND_CASES = [
    ("Approve", {"status": "refunded", "refunded": 100}, [("o-1", 100)]),
    ({"Partial": {"amount": 40}}, {"status": "refunded", "refunded": 40}, [("o-1", 40)]),
    ({"Reject": {"reason": "duplicate"}}, {"status": "declined: duplicate", "refunded": 0}, []),
]


@pytest.mark.parametrize("how", HOW)
@pytest.mark.parametrize(("answer", "output", "refunds"), REFUND_CASES, ids=["unit", "payload", "payload-reason"])
async def test_refund_answers(write, mode: str, how: str, answer: Any, output: dict, refunds: list) -> None:
    issued: list = []

    def issue_refund(order_id: str, amount: float) -> dict:
        issued.append((order_id, amount))
        return {"amount": amount, "refund_id": "rf-1"}

    seen: list[AskRequest] = []
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": variant(mode, issue_refund)},
        humans={"caller": variant(mode, _caller(how, answer, seen))},
    )
    r = await _answer(a, how, "review.on.ask", answer, order_id="o-1", amount=100)
    assert r.status == "completed", r
    assert r.output == output
    assert issued == refunds
    (req,) = seen
    assert isinstance(req, AskRequest)
    assert req.question == "Refund 100 for order o-1?"
    assert req.key == req.ask_id == "review.on.ask"
    assert (req.step, req.to, req.select, req.custom) == ("review", "caller", "one", False)
    assert [c.value for c in req.choices] == ["Approve", "Partial", "Reject"]
    assert req.choices[0].form is None and req.choices[1].form is not None
    assert req.answer_schema
    assert AskRequest._from_dict(req.to_dict()) == req


SHAPES = [
    ('ask("Handle?", Handling)', "approve", "approve"),
    ('ask("Handle?", Handling, custom: true)', "deny", "deny"),
    ('ask("Handle?", Handling, custom: true)', {"custom": "call them"}, {"custom": "call them"}),
    ('ask("Refund?", RefundChoice)', {"Partial": {"amount": 2.5}}, {"Partial": {"amount": 2.5}}),
    ('ask("Draft?", ["short", "long"])', "long", "long"),
    ('ask("Pick?", $input.suggested)', "s2", "s2"),
    ('ask("Tags?", ["p1", "p2", "p3"], select: many, min: 1, max: 2)', ["p3", "p1"], ["p1", "p3"]),
    (
        'ask("Labels?", ["a", "b"], select: many, custom: true)',
        {"picked": ["b"], "custom": "c"},
        {"picked": ["b"], "custom": "c"},
    ),
]
SHAPE_IDS = ["one-unit", "one-custom-pick", "one-custom-text", "one-payload", "literal-list", "dynamic-list", "many", "many-custom"]


@pytest.mark.parametrize("how", HOW)
@pytest.mark.parametrize(("expr", "answer", "stored"), SHAPES, ids=SHAPE_IDS)
async def test_answer_shapes_round_trip(write, mode: str, how: str, expr: str, answer: Any, stored: Any) -> None:
    seen: list[AskRequest] = []
    a = agenz.agent(write("ask", ask_agent(expr)), humans={"caller": variant(mode, _caller(how, answer, seen))})
    r = await _answer(a, how, "finish.output.answer.ask", answer, suggested=["s1", "s2"])
    assert r.status == "completed", r
    assert r.output == {"answer": stored}
    (req,) = seen
    assert req.select == ("many" if "select: many" in expr else "one")
    assert req.custom == ("custom: true" in expr)


INVALID = [
    ('ask("Handle?", Handling)', "maybe"),
    ('ask("Handle?", Handling)', {"custom": "x"}),
    ('ask("Refund?", RefundChoice)', {"Partial": {"amount": "forty"}}),
    ('ask("Refund?", RefundChoice)', {"Partial": {}}),
    ('ask("Tags?", ["p1", "p2", "p3"], select: many, min: 1, max: 2)', ["p1", "p2", "p3"]),
    ('ask("Tags?", ["p1", "p2", "p3"], select: many, min: 1, max: 2)', []),
    ('ask("Tags?", ["p1", "p2", "p3"], select: many, min: 1, max: 2)', ["p9"]),
]
INVALID_IDS = ["not-a-choice", "custom-not-allowed", "payload-type", "payload-missing", "too-many", "too-few", "unknown-pick"]


@pytest.mark.parametrize(("expr", "answer"), INVALID, ids=INVALID_IDS)
async def test_invalid_answers_on_resume_raise_and_the_run_stays_paused(write, expr: str, answer: Any) -> None:
    a = agenz.agent(write("ask", ask_agent(expr)))  # nobody answers: the run pauses
    r = await a.run(suggested=[])
    assert r.status == "paused"
    with pytest.raises(InvalidAnswerError) as ei:
        await a.resume(r.run_id, {"finish.output.answer.ask": answer})
    assert ei.value.key == "finish.output.answer.ask"
    got = await a.get(r.run_id)
    assert got is not None and got.status == "paused"


@pytest.mark.parametrize(("expr", "answer"), INVALID, ids=INVALID_IDS)
async def test_invalid_immediate_answers_fail_the_run(write, mode: str, expr: str, answer: Any) -> None:
    a = agenz.agent(write("ask", ask_agent(expr)), humans={"caller": variant(mode, lambda req: answer)})
    r = await a.run(suggested=[])
    assert r.status == "failed"
    assert r.error.kind == "invalid_answer"


@pytest.mark.parametrize("defer", [Defer(), Defer], ids=["instance", "class"])
async def test_defer_instance_or_class(write, mode: str, defer: Any) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r"}},
        humans={"caller": variant(mode, lambda req: defer)},
    )
    r = await a.run(order_id="o-1", amount=5)
    assert r.status == "paused"
    assert r.output is None and r.pending[0].run_id == r.run_id
    r2 = await a.resume(r.run_id, {"review.on.ask": "Approve"})
    assert r2.output == {"status": "refunded", "refunded": 5}
    with pytest.raises(NotPausedError) as ei:
        await a.resume(r.run_id, {"review.on.ask": "Approve"})
    assert (ei.value.run_id, ei.value.status) == (r.run_id, "completed")


async def test_human_callback_exception_fails_the_run(write, mode: str) -> None:
    def caller(req: AskRequest) -> Any:
        raise RuntimeError("queue unavailable")

    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order_id, amount: {}},
        humans={"caller": variant(mode, caller)},
    )
    r = await a.run(order_id="o-1", amount=100)
    assert r.status == "failed"
    assert r.error.kind == "host"
    assert "RuntimeError: queue unavailable" in r.error.message


@pytest.mark.parametrize("key", ["b.input.text.ask#1", "b.input.text.ask"], ids=["full-key", "bare-ask-id"])
async def test_ask_in_a_parallel_branch(write, mode: str, key: str) -> None:
    calls = []

    def echo(text: str) -> str:
        calls.append(text)
        return text

    a = agenz.agent(
        write("par-ask", PARALLEL_ASK),
        tools={"echo": variant(mode, echo)},
        humans={"caller": variant(mode, lambda req: Defer())},
    )
    r = await a.run()
    assert r.status == "paused", r
    (p,) = r.pending
    assert p.key == "b.input.text.ask#1" and p.branch == 1 and p.to == "caller"
    assert calls == ["from a"]
    r2 = await a.resume(r.run_id, {key: "y"})
    assert r2.output == {"results": ["from a", "y"]}
    assert calls == ["from a", "y"]
