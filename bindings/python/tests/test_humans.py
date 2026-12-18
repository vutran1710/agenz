"""Who answers an ask. A plain `ask(...)` asks the run's caller; `ask:<name>(...)` asks a
person declared under `humans:`. In order: the ask handler the host registered for that
name, else the person's channel (`http` is built in), else nobody and the run pauses
until `resume`. The registration check fails for an ask handler for a name the agent does
not declare (other than `caller`), and for a channel kind with no plugin when no ask
handler answers that person."""

from __future__ import annotations

import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

import agenz
from agenz import AskRequest, Defer, RegistrationError

from .agents import ONCALL, http_agent, people_agent
from .conftest import variant

PLAIN = 'ask("Publish?", Verdict)'
MODERATOR = 'ask:moderator("Publish?", Verdict)'

# (asked, ask handlers registered by name -> what they return, who the ask goes to,
#  the status of the run)
WHO = [
    (PLAIN, {}, "caller", "paused"),
    (PLAIN, {"caller": "Approve"}, "caller", "completed"),
    (PLAIN, {"caller": Defer()}, "caller", "paused"),
    (PLAIN, {"moderator": "Approve"}, "caller", "paused"),
    (MODERATOR, {}, "moderator", "paused"),
    (MODERATOR, {"moderator": "Approve"}, "moderator", "completed"),
    (MODERATOR, {"moderator": Defer()}, "moderator", "paused"),
    (MODERATOR, {"caller": "Approve"}, "moderator", "paused"),
]
WHO_IDS = [
    "caller-nobody-answers",
    "caller-answered",
    "caller-defers",
    "caller-only-moderator-registered",
    "moderator-nobody-answers",
    "moderator-answered",
    "moderator-defers",
    "moderator-only-caller-registered",
]


@pytest.mark.parametrize(("expr", "replies", "to", "status"), WHO, ids=WHO_IDS)
async def test_who_answers(write, mode: str, expr: str, replies: dict[str, Any], to: str, status: str) -> None:
    seen: list[tuple[str, str]] = []

    def callback(name: str, reply: Any):
        def answer(req: AskRequest) -> Any:
            seen.append((name, req.to))
            return reply

        return answer

    a = agenz.agent(write("people", people_agent(expr)))
    for name, reply in replies.items():
        a.add_ask(name, variant(mode, callback(name, reply)))
    r = await a.run()
    assert r.status == status, r
    # Only the callback registered for the person asked is called.
    assert seen == ([(to, to)] if to in replies else [])
    if status == "completed":
        assert r.output == {"verdict": "Approve"} and r.pending == []
        return
    (p,) = r.pending
    assert (p.to, p.key) == (to, "decide.output.verdict.ask")
    r2 = await a.resume(r.run_id, {p.key: "Reject"})
    assert r2.status == "completed" and r2.output == {"verdict": "Reject"}


# (names the host registers ask handlers for, the ones the check reports)
UNKNOWN = [
    (["caller"], []),
    (["moderator"], []),
    (["caller", "moderator"], []),
    (["modrator"], ["modrator"]),
    (["cli"], ["cli"]),  # once a built-in hook name; now just a person the agent does not declare
    (["zed", "caller", "modrator"], ["modrator", "zed"]),
]
UNKNOWN_IDS = ["caller", "declared", "caller-and-declared", "typo", "old-builtin-name", "several"]


@pytest.mark.parametrize("how", ["decorator", "up-front"])
@pytest.mark.parametrize(("names", "unknown"), UNKNOWN, ids=UNKNOWN_IDS)
def test_ask_handlers_for_undeclared_people_fail_the_check(
    write, how: str, names: list[str], unknown: list[str]
) -> None:
    path = write("people", people_agent(MODERATOR))

    def register() -> agenz.Agent:
        if how == "up-front":
            return agenz.agent(path, humans={n: lambda req: "Approve" for n in names})
        a = agenz.agent(path)
        for n in names:
            a.ask(n)(lambda req: "Approve")
        a.check()
        return a

    if not unknown:
        assert register().sealed
        return
    with pytest.raises(RegistrationError) as ei:
        register()
    e = ei.value
    assert e.unknown_humans == unknown
    assert (e.missing_tools, e.missing_handlers, e.missing_adapters, e.missing_channels) == ([], [], [], [])
    assert e.signature_conflicts == []
    assert all(n in str(e) for n in unknown), str(e)


# (when the check runs, ask handlers registered by name -> what they return,
#  missing channels, unknown humans, the status of the run once the check passes)
CHANNELS = [
    ("check", {}, ["oncall (slack)"], [], None),
    ("first-run", {}, ["oncall (slack)"], [], None),
    ("up-front", {"caller": "Approve"}, ["oncall (slack)"], [], None),
    ("up-front", {"oncal": "Approve"}, ["oncall (slack)"], ["oncal"], None),
    ("check", {"oncall": "Approve"}, [], [], "completed"),
    ("up-front", {"oncall": "Approve"}, [], [], "completed"),
    ("first-run", {"oncall": Defer()}, [], [], "paused"),
]
CHANNEL_IDS = [
    "no-handler-check",
    "no-handler-first-run",
    "only-a-caller-handler",
    "handler-for-a-typo",
    "handler-check",
    "handler-up-front",
    "handler-defers",
]


@pytest.mark.parametrize(("how", "replies", "missing", "unknown", "status"), CHANNELS, ids=CHANNEL_IDS)
async def test_a_channel_kind_without_a_plugin(
    write, how: str, replies: dict[str, Any], missing: list[str], unknown: list[str], status: str | None
) -> None:
    """`oncall` is reached on `slack`, a kind only a Rust plugin provides: the binding's
    host must answer for them with an ask handler."""
    seen: list[str] = []

    def handler(reply: Any):
        def answer(req: AskRequest) -> Any:
            seen.append(req.to)
            return reply

        return answer

    path = write("oncall", ONCALL)

    async def register_and_run() -> agenz.RunResult:
        if how == "up-front":
            a = agenz.agent(path, humans={n: handler(reply) for n, reply in replies.items()})
        else:
            a = agenz.agent(path)  # loading alone does not check
            for n, reply in replies.items():
                a.ask(n)(handler(reply))
            if how == "check":
                a.check()
        return await a.run()

    if missing:
        with pytest.raises(RegistrationError) as ei:
            await register_and_run()
        e = ei.value
        assert (e.missing_channels, e.unknown_humans) == (missing, unknown)
        assert (e.missing_tools, e.missing_handlers, e.missing_adapters) == ([], [], [])
        assert "oncall (slack)" in str(e)
        assert seen == []
        return
    r = await register_and_run()
    assert r.status == status, r
    assert seen == ["oncall"]
    if status == "completed":
        assert r.output == {"verdict": "Approve"}
    else:
        assert [p.to for p in r.pending] == ["oncall"]


# -- people reached over HTTP --------------------------------------------------------------


class AskServer(ThreadingHTTPServer):
    """A local stand-in for a person's `http` channel: answers each POST with the next
    scripted `(status, body)` and records what it received."""

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), _AskHandler)
        self.replies: list[tuple[int, dict[str, Any]]] = []
        self.received: list[tuple[str, dict[str, str], dict[str, Any]]] = []
        """(path with the query string, headers, JSON body) of each request."""

    @property
    def url(self) -> str:
        return f"http://127.0.0.1:{self.server_port}/asks"


class _AskHandler(BaseHTTPRequestHandler):
    server: AskServer

    def do_POST(self) -> None:
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        self.server.received.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        status, reply = self.server.replies.pop(0) if self.server.replies else (500, {"error": "no reply scripted"})
        data = json.dumps(reply).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, format: str, *args: Any) -> None:
        pass


@pytest.fixture
def ask_server() -> Iterator[AskServer]:
    srv = AskServer()
    t = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    t.start()
    yield srv
    srv.shutdown()
    srv.server_close()
    t.join()


ANSWER = (200, {"answer": "Approve"})
BUSY = (503, {"error": "busy"})

# (the server's replies, what an `admin` ask handler returns (None: no handler),
#  the run's status, its verdict, how many POSTs arrive)
HTTP = [
    ([ANSWER], None, "completed", "Approve", 1),
    ([BUSY, ANSWER], None, "completed", "Approve", 2),
    ([BUSY, BUSY], None, "failed", None, 2),
    ([(400, {"error": "bad request"})], None, "failed", None, 1),
    ([ANSWER], "Reject", "completed", "Reject", 0),
    ([ANSWER], Defer(), "paused", None, 0),
]
HTTP_IDS = [
    "answers",
    "retries-after-503",
    "gives-up-after-the-retries",
    "client-error-is-not-retried",
    "ask-handler-wins-over-http",
    "deferring-ask-handler-pauses",
]


@pytest.mark.parametrize(("replies", "callback", "status", "verdict", "posts"), HTTP, ids=HTTP_IDS)
async def test_http_person(
    write, ask_server: AskServer, replies: list, callback: Any, status: str, verdict: str | None, posts: int
) -> None:
    ask_server.replies = list(replies)
    humans = None if callback is None else {"admin": lambda req: callback}
    a = agenz.agent(write("http", http_agent(ask_server.url)), env={"OPS_TOKEN": "t0k"}, humans=humans)
    r = await a.run()
    assert r.status == status, r
    assert len(ask_server.received) == posts
    if status == "completed":
        assert r.output == {"verdict": verdict} and r.pending == []
    elif status == "failed":
        assert r.error is not None and r.error.kind == "host" and "admin" in r.error.message, r.error
    else:
        assert [p.to for p in r.pending] == ["admin"]
    key = "decide.output.verdict.ask"
    for path, headers, body in ask_server.received:
        assert path == "/asks?team=ops"  # `params`
        assert (body["to"], body["key"], body["run_id"]) == ("admin", key, r.run_id)
        assert body["question"] == "Refund?" and [c["value"] for c in body["choices"]] == ["Approve", "Reject"]
        assert headers["authorization"] == "Bearer t0k"
        # The same key on every attempt, so the receiver can tell a retry from a new ask.
        assert headers["idempotency-key"] == f"{r.run_id}/{key}"
