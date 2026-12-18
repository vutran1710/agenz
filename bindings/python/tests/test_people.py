"""Who answers an ask. `ask: user` asks the implicit `user` (an agent without an `ask:`
block); `ask: <name>` asks a person declared in the `ask:` block. In order: the person
handler the app registered for that name, else the person's channel (`http` is built in),
else nobody and the run pauses until `resume`. The registration check fails for a person
handler for a name the agent does not declare (other than `user`), for a person declared
`{}` with no handler, and for a channel kind with no plugin when no handler answers that
person."""

from __future__ import annotations

import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

import agenz
from agenz import AskRequest, Defer, RegistrationError

from .agents import ASK_CUSTOMER, ASK_MODERATOR, ASK_USER, ONCALL, http_agent
from .conftest import variant

# (the agent, person handlers registered by name -> what they return, who the ask goes
#  to, the status of the run)
WHO = [
    (ASK_USER, {}, "user", "paused"),
    (ASK_USER, {"user": "approve"}, "user", "completed"),
    (ASK_USER, {"user": Defer()}, "user", "paused"),
    (ASK_MODERATOR, {}, "moderator", "paused"),
    (ASK_MODERATOR, {"moderator": "approve"}, "moderator", "completed"),
    (ASK_MODERATOR, {"moderator": Defer()}, "moderator", "paused"),
    (ASK_MODERATOR, {"user": "approve"}, "moderator", "paused"),
    (ASK_CUSTOMER, {"customer": "approve"}, "customer", "completed"),
    (ASK_CUSTOMER, {"customer": Defer()}, "customer", "paused"),
]
WHO_IDS = [
    "user-nobody-answers",
    "user-answered",
    "user-defers",
    "moderator-nobody-answers",
    "moderator-answered",
    "moderator-defers",
    "moderator-only-user-registered",
    "app-person-answered",
    "app-person-defers",
]


@pytest.mark.parametrize(("src", "replies", "to", "status"), WHO, ids=WHO_IDS)
async def test_who_answers(write, mode: str, src: str, replies: dict[str, Any], to: str, status: str) -> None:
    seen: list[tuple[str, str]] = []

    def callback(name: str, reply: Any):
        def answer(req: AskRequest) -> Any:
            seen.append((name, req.to))
            return reply

        return answer

    a = agenz.agent(write("people", src))
    for name, reply in replies.items():
        a.add_person(name, variant(mode, callback(name, reply)))
    r = await a.run()
    assert r.status == status, r
    # Only the handler registered for the person asked is called.
    assert seen == ([(to, to)] if to in replies else [])
    if status == "completed":
        assert r.output == "approve" and r.pending == []
        return
    (p,) = r.pending
    assert (p.to, p.key) == (to, "decide")
    r2 = await a.resume(r.run_id, {p.key: "reject"})
    assert r2.status == "completed" and r2.output == "reject"


# (names the app registers person handlers for, the ones the check reports)
UNKNOWN = [
    (["user"], []),
    (["moderator"], []),
    (["user", "moderator"], []),
    (["modrator"], ["modrator"]),
    (["caller"], ["caller"]),  # the implicit person's old name
    (["zed", "user", "modrator"], ["modrator", "zed"]),
]
UNKNOWN_IDS = ["user", "declared", "user-and-declared", "typo", "old-implicit-name", "several"]


@pytest.mark.parametrize("how", ["decorator", "up-front"])
@pytest.mark.parametrize(("names", "unknown"), UNKNOWN, ids=UNKNOWN_IDS)
def test_person_handlers_for_undeclared_people_fail_the_check(
    write, how: str, names: list[str], unknown: list[str]
) -> None:
    path = write("people", ASK_MODERATOR)

    def register() -> agenz.Agent:
        if how == "up-front":
            return agenz.agent(path, people={n: lambda req: "approve" for n in names})
        a = agenz.agent(path)
        for n in names:
            a.person(n)(lambda req: "approve")
        a.check()
        return a

    if not unknown:
        assert register().sealed
        return
    with pytest.raises(RegistrationError) as ei:
        register()
    e = ei.value
    assert e.unknown_people == unknown
    assert (e.missing_tools, e.missing_handlers, e.missing_gateways, e.missing_channels) == ([], [], [], [])
    assert e.missing_people == [] and e.signature_conflicts == []
    assert all(n in str(e) for n in unknown), str(e)


def test_a_person_declared_app_needs_a_handler(write) -> None:
    a = agenz.agent(write("customer", ASK_CUSTOMER))
    assert a.requirements["people"] == ["customer"] and a.people == {"customer": "app"}
    with pytest.raises(RegistrationError) as ei:
        a.check()
    assert ei.value.missing_people == ["customer"]
    assert ei.value.unknown_people == [] and ei.value.missing_channels == []
    assert "customer" in str(ei.value)


def test_the_person_decorator_defaults_to_the_function_name(write) -> None:
    a = agenz.agent(write("customer", ASK_CUSTOMER))

    @a.person
    def customer(req: AskRequest) -> str:
        return "approve"

    a.check()
    assert a.sealed and customer(None) == "approve"  # type: ignore[arg-type]


# (when the check runs, person handlers registered by name -> what they return,
#  missing channels, unknown people, the status of the run once the check passes)
CHANNELS = [
    ("check", {}, ["oncall (slack)"], [], None),
    ("first-run", {}, ["oncall (slack)"], [], None),
    ("up-front", {"user": "approve"}, ["oncall (slack)"], [], None),
    ("up-front", {"oncal": "approve"}, ["oncall (slack)"], ["oncal"], None),
    ("check", {"oncall": "approve"}, [], [], "completed"),
    ("up-front", {"oncall": "approve"}, [], [], "completed"),
    ("first-run", {"oncall": Defer()}, [], [], "paused"),
]
CHANNEL_IDS = [
    "no-handler-check",
    "no-handler-first-run",
    "only-a-user-handler",
    "handler-for-a-typo",
    "handler-check",
    "handler-up-front",
    "handler-defers",
]


@pytest.mark.parametrize(("how", "replies", "missing", "unknown", "status"), CHANNELS, ids=CHANNEL_IDS)
async def test_a_channel_kind_without_a_plugin(
    write, how: str, replies: dict[str, Any], missing: list[str], unknown: list[str], status: str | None
) -> None:
    """`oncall` is reached on `slack`, a kind only a plugin provides: without one, the app
    must answer for them with a person handler."""
    seen: list[str] = []

    def handler(reply: Any):
        def answer(req: AskRequest) -> Any:
            seen.append(req.to)
            return reply

        return answer

    path = write("oncall", ONCALL)

    async def register_and_run() -> agenz.RunResult:
        if how == "up-front":
            a = agenz.agent(path, people={n: handler(reply) for n, reply in replies.items()})
        else:
            a = agenz.agent(path)  # loading alone does not check
            for n, reply in replies.items():
                a.person(n)(handler(reply))
            if how == "check":
                a.check()
        return await a.run()

    if missing:
        with pytest.raises(RegistrationError) as ei:
            await register_and_run()
        e = ei.value
        assert (e.missing_channels, e.unknown_people) == (missing, unknown)
        assert (e.missing_tools, e.missing_handlers, e.missing_gateways, e.missing_people) == ([], [], [], [])
        assert "oncall (slack)" in str(e)
        assert seen == []
        return
    r = await register_and_run()
    assert r.status == status, r
    assert seen == ["oncall"]
    if status == "completed":
        assert r.output == "approve"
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


ANSWER = (200, {"answer": "approve"})
BUSY = (503, {"error": "busy"})

# (the server's replies, what an `admin` person handler returns (None: no handler),
#  the run's status, its verdict, how many POSTs arrive)
HTTP = [
    ([ANSWER], None, "completed", "approve", 1),
    ([BUSY, ANSWER], None, "completed", "approve", 2),
    ([BUSY, BUSY], None, "failed", None, 2),
    ([(400, {"error": "bad request"})], None, "failed", None, 1),
    ([ANSWER], "reject", "completed", "reject", 0),
    ([ANSWER], Defer(), "paused", None, 0),
]
HTTP_IDS = [
    "answers",
    "retries-after-503",
    "gives-up-after-the-retries",
    "client-error-is-not-retried",
    "person-handler-wins-over-http",
    "deferring-person-handler-pauses",
]


@pytest.mark.parametrize(("replies", "callback", "status", "verdict", "posts"), HTTP, ids=HTTP_IDS)
async def test_http_person(
    write, ask_server: AskServer, replies: list, callback: Any, status: str, verdict: str | None, posts: int
) -> None:
    ask_server.replies = list(replies)
    people = None if callback is None else {"admin": lambda req: callback}
    a = agenz.agent(write("http", http_agent(ask_server.url)), env={"OPS_TOKEN": "t0k"}, people=people)
    r = await a.run()
    assert r.status == status, r
    assert len(ask_server.received) == posts
    if status == "completed":
        assert r.output == verdict and r.pending == []
    elif status == "failed":
        assert r.error is not None and r.error.kind == "host" and "admin" in r.error.message, r.error
    else:
        assert [p.to for p in r.pending] == ["admin"]
    key = "decide"
    for path, headers, body in ask_server.received:
        assert path == "/asks?team=ops"  # `params`
        assert (body["to"], body["key"], body["run_id"]) == ("admin", key, r.run_id)
        assert body["question"] == "Refund?" and [c["value"] for c in body["choices"]] == ["approve", "reject"]
        assert headers["authorization"] == "Bearer t0k"
        # The same key on every attempt, so the receiver can tell a retry from a new ask.
        assert headers["idempotency-key"] == f"{r.run_id}/{key}"
