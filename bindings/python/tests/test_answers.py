"""Answers to asks: answering now (a person handler for `user`) vs deferring and resuming,
every answer shape, tool confirmations, inline asks, and invalid answers. Answer cases
run both ways (`how`) and with sync and async callbacks (`mode`)."""

from __future__ import annotations

from typing import Any

import pytest

import agenz
from agenz import AskRequest, Confirm, Defer, InvalidAnswerError, NotPausedError

from .agents import CONFIRM, INLINE_ASK, PARALLEL_ASK, REFUND, ask_agent
from .conftest import variant

HOW = ["immediate", "deferred"]


async def _answer(
    a: agenz.Agent, how: str, key: str, answer: Any, input: str = "", context: dict | None = None
) -> agenz.RunResult:
    """Run `a` and get `answer` to the ask `key` either from the handler or via resume."""
    r = await a.run(input, context=context)
    if how == "deferred":
        assert r.status == "paused", r
        assert [p.key for p in r.pending] == [key]
        r = await a.resume(r.run_id, {key: answer})
    return r


def _user(how: str, answer: Any, seen: list[AskRequest]):
    def user(req: AskRequest) -> Any:
        seen.append(req)
        return answer if how == "immediate" else Defer()

    return user


REFUND_CASES = [
    ("approve", {"status": "refunded", "refunded": 100}, [("o-1", 100)]),
    ({"partial": {"amount": 40}}, {"status": "refunded", "refunded": 40}, [("o-1", 40)]),
    ({"reject": {"reason": "duplicate"}}, {"status": "declined: duplicate", "refunded": 0}, []),
]


@pytest.mark.parametrize("how", HOW)
@pytest.mark.parametrize(("answer", "output", "refunds"), REFUND_CASES, ids=["plain", "fields", "fields-reason"])
async def test_refund_answers(write, mode: str, how: str, answer: Any, output: dict, refunds: list) -> None:
    issued: list = []

    def issue_refund(order: str, amount: float) -> dict:
        issued.append((order, amount))
        return {"amount": amount, "refund_id": "rf-1"}

    seen: list[AskRequest] = []
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": variant(mode, issue_refund)},
        people={"user": variant(mode, _user(how, answer, seen))},
    )
    r = await _answer(a, how, "review", answer, "refund please", {"order": "o-1", "amount": 100})
    assert r.status == "completed", r
    assert r.output == output
    assert issued == refunds
    (req,) = seen
    assert isinstance(req, AskRequest)
    assert req.question == "Refund 100 for order o-1?"
    assert req.key == "review" and req.ask_id
    assert (req.step, req.to, req.kind, req.pick, req.allow_other) == ("review", "user", "ask", "one", False)
    assert req.confirm is None
    assert [c.value for c in req.choices] == ["approve", "partial", "reject"]
    assert req.choices[0].form is None and req.choices[1].form is not None
    assert req.answer_schema
    assert AskRequest._from_dict(req.to_dict()) == req


SHAPES = [
    ('    question: "Handle?"\n    choices: Handling', "approve", "approve"),
    ('    question: "Handle?"\n    choices: Handling\n    allow_other: true', "deny", "deny"),
    ('    question: "Handle?"\n    choices: Handling\n    allow_other: true', {"other": "call them"}, {"other": "call them"}),
    ('    question: "Refund?"\n    choices: Refund', {"partial": {"amount": 2.5}}, {"partial": {"amount": 2.5}}),
    ('    question: "Sure?"\n    choices: yes/no', "yes", True),
    ('    question: "Sure?"\n    choices: yes/no', False, False),
    (
        '    question: "Tags?"\n    choices: Tags\n    pick: many\n    min: 1\n    max: 2',
        ["p3", "p1"],
        {"picked": ["p3", "p1"]},
    ),
    (
        '    question: "Tags?"\n    choices: Tags\n    pick: many\n    allow_other: true',
        {"picked": ["p2"], "other": "p9"},
        {"picked": ["p2"], "other": "p9"},
    ),
]
SHAPE_IDS = [
    "one",
    "one-other-allowed-pick",
    "one-other-text",
    "choice-fields",
    "yes-no-text",
    "yes-no-bool",
    "many",
    "many-other",
]


@pytest.mark.parametrize("how", HOW)
@pytest.mark.parametrize(("fields", "answer", "stored"), SHAPES, ids=SHAPE_IDS)
async def test_answer_shapes_round_trip(write, mode: str, how: str, fields: str, answer: Any, stored: Any) -> None:
    seen: list[AskRequest] = []
    a = agenz.agent(write("ask", ask_agent(fields)), people={"user": variant(mode, _user(how, answer, seen))})
    r = await _answer(a, how, "answer", answer)
    assert r.status == "completed", r
    assert r.output == stored
    (req,) = seen
    assert req.pick == ("many" if "pick: many" in fields else "one")
    assert req.allow_other == ("allow_other: true" in fields)


INVALID = [
    ('    question: "Handle?"\n    choices: Handling', "maybe"),
    ('    question: "Handle?"\n    choices: Handling', {"other": "x"}),
    ('    question: "Refund?"\n    choices: Refund', {"partial": {"amount": "forty"}}),
    ('    question: "Refund?"\n    choices: Refund', {"partial": {}}),
    ('    question: "Sure?"\n    choices: yes/no', "maybe"),
    ('    question: "Tags?"\n    choices: Tags\n    pick: many\n    min: 1\n    max: 2', ["p1", "p2", "p3"]),
    ('    question: "Tags?"\n    choices: Tags\n    pick: many\n    min: 1\n    max: 2', []),
    ('    question: "Tags?"\n    choices: Tags\n    pick: many\n    min: 1\n    max: 2', ["p9"]),
]
INVALID_IDS = [
    "not-a-choice",
    "other-not-allowed",
    "field-type",
    "field-missing",
    "not-yes-no",
    "too-many",
    "too-few",
    "unknown-pick",
]
@pytest.mark.parametrize(("fields", "answer"), INVALID, ids=INVALID_IDS)
async def test_invalid_answers_on_resume_raise_and_the_run_stays_paused(write, fields: str, answer: Any) -> None:
    a = agenz.agent(write("ask", ask_agent(fields)))  # nobody answers `user`: the run pauses
    r = await a.run()
    assert r.status == "paused"
    with pytest.raises(InvalidAnswerError) as ei:
        await a.resume(r.run_id, {"answer": answer})
    assert ei.value.key == "answer"
    got = await a.get(r.run_id)
    assert got is not None and got.status == "paused"


@pytest.mark.parametrize(("fields", "answer"), INVALID, ids=INVALID_IDS)
async def test_invalid_immediate_answers_fail_the_run(write, mode: str, fields: str, answer: Any) -> None:
    a = agenz.agent(write("ask", ask_agent(fields)), people={"user": variant(mode, lambda req: answer)})
    r = await a.run()
    assert r.status == "failed"
    assert r.error.kind == "invalid_answer"


@pytest.mark.parametrize("defer", [Defer(), Defer], ids=["instance", "class"])
async def test_defer_instance_or_class(write, mode: str, defer: Any) -> None:
    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order, amount: {"amount": amount, "refund_id": "r"}},
        people={"user": variant(mode, lambda req: defer)},
    )
    r = await a.run("refund", context={"order": "o-1", "amount": 5})
    assert r.status == "paused"
    assert r.output is None and r.pending[0].run_id == r.run_id
    r2 = await a.resume(r.run_id, {"review": "approve"})
    assert r2.output == {"status": "refunded", "refunded": 5}
    with pytest.raises(NotPausedError) as ei:
        await a.resume(r.run_id, {"review": "approve"})
    assert (ei.value.run_id, ei.value.status) == (r.run_id, "completed")


async def test_person_handler_exception_fails_the_run(write, mode: str) -> None:
    def user(req: AskRequest) -> Any:
        raise RuntimeError("queue unavailable")

    a = agenz.agent(
        write("refund", REFUND),
        tools={"issue_refund": lambda order, amount: {}},
        people={"user": variant(mode, user)},
    )
    r = await a.run("refund", context={"order": "o-1", "amount": 100})
    assert r.status == "failed"
    assert r.error.kind == "host"
    assert "RuntimeError: queue unavailable" in r.error.message


CONFIRMS = [("yes", {"refund_id": "R-1"}, [("A-1", 30)]), ("no", {"declined": True, "by": "user"}, [])]


@pytest.mark.parametrize("how", HOW)
@pytest.mark.parametrize(("answer", "refund", "calls"), CONFIRMS, ids=["yes", "no"])
async def test_tool_confirmation(write, mode: str, how: str, answer: str, refund: dict, calls: list) -> None:
    made: list = []

    def issue_refund(order: str, amount: float) -> dict:
        made.append((order, amount))
        return {"refund_id": "R-1"}

    seen: list[AskRequest] = []
    a = agenz.agent(
        write("confirm", CONFIRM),
        tools={"issue_refund": variant(mode, issue_refund)},
        people={"user": variant(mode, _user(how, answer, seen))},
    )
    r = await _answer(a, how, "refund.confirm", answer, context={"order": "A-1", "amount": 30})
    assert r.status == "completed", r
    assert r.output == {"refund": refund}
    assert made == calls
    (req,) = seen
    assert (req.kind, req.key, req.step, req.to) == ("confirm", "refund.confirm", "refund", "user")
    assert req.confirm == Confirm(tool="issue_refund", input={"order": "A-1", "amount": 30})
    assert req.question == "Refund 30 on order A-1?"
    assert AskRequest._from_dict(req.to_dict()) == req


@pytest.mark.parametrize("how", HOW)
async def test_inline_ask(write, mode: str, how: str) -> None:
    sent: list[str] = []

    def send(body: str) -> dict:
        sent.append(body)
        return {"sent": body}

    seen: list[AskRequest] = []
    a = agenz.agent(
        write("inline", INLINE_ASK),
        tools={"send": variant(mode, send)},
        people={"user": variant(mode, _user(how, "long", seen))},
    )
    r = await _answer(a, how, "send.with.body", "long", context={"drafts": ["short", "long"]})
    assert r.status == "completed", r
    assert r.output == {"sent": "long"}
    assert sent == ["long"]
    (req,) = seen
    assert (req.key, req.step, req.question) == ("send.with.body", "send", "Which draft?")
    assert [c.value for c in req.choices] == ["short", "long"]


async def test_an_inline_answer_must_be_offered(write) -> None:
    a = agenz.agent(write("inline", INLINE_ASK), tools={"send": lambda body: body})
    r = await a.run(context={"drafts": ["short", "long"]})
    with pytest.raises(InvalidAnswerError, match="offered"):
        await a.resume(r.run_id, {"send.with.body": "medium"})
    r = await a.resume(r.run_id, {"send.with.body": "short"})
    assert r.output == "short"


async def test_ask_in_a_parallel_branch(write, mode: str) -> None:
    calls = []

    def echo(text: str) -> str:
        calls.append(text)
        return text

    a = agenz.agent(
        write("par-ask", PARALLEL_ASK),
        tools={"echo": variant(mode, echo)},
        people={"user": variant(mode, lambda req: Defer())},
    )
    r = await a.run(context={"options": ["x", "y"]})
    assert r.status == "paused", r
    (p,) = r.pending
    assert (p.key, p.step, p.to) == ("b.with.text", "b", "user")
    assert calls == ["start", "from a"]
    r2 = await a.resume(r.run_id, {"b.with.text": "y"})
    assert r2.output == ["from a", "y"]
    assert calls == ["start", "from a", "y"]
