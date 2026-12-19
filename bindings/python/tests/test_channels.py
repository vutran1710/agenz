"""Channel plugins written in Python: how questions reach the people declared with
`ask.<name>.<kind>`. Every behaviour runs over each way to register one (`FORMS`):
`@agent.channel(kind)`, `agent.add_channel(plugin)`, `agent.add_channel(kind, ask)` and
`agent(..., channels=[plugin])`; answers also over sync and async plugins (`mode`)."""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from typing import Any

import pytest

import agenz
from agenz import AskRequest, CallContext, Channel, ConfigError, Defer, Person, RegistrationError

from .agents import HTTP_SIGNED, ONCALL_SLACK
from .conftest import variant

ENV = {"SLACK_TOKEN": "xoxb-test"}
ONCALL = Person(name="oncall", channel="slack", config={"channel": "#ops", "token": "xoxb-test"})
KEY = "decide"

FORMS = ["decorator", "object", "add_channel", "up-front"]


class Plugin:
    """A duck-typed plugin object (`kind`, `ask`, optional `check`)."""

    def __init__(self, kind: str, ask: Callable[..., Any], check: Callable[..., Any] | None = None) -> None:
        self.kind = kind
        self.ask = ask
        if check is not None:
            self.check = check


def _agent(
    write,
    form: str,
    ask: Callable[..., Any],
    *,
    check: Callable[..., Any] | None = None,
    kind: str = "slack",
    src: str = ONCALL_SLACK,
    people: dict[str, Callable[..., Any]] | None = None,
) -> agenz.Agent:
    """The agent in `src`, with the plugin `kind` registered the `form` way."""
    path = write("channel", src)
    if form == "up-front":
        return agenz.agent(path, env=ENV, channels=[Plugin(kind, ask, check)], people=people)
    a = agenz.agent(path, env=ENV)
    for name, fn in (people or {}).items():
        a.add_person(name, fn)
    if form == "decorator":
        a.channel(kind, check=check)(ask)
    elif form == "object":
        a.add_channel(Plugin(kind, ask, check))
    else:
        a.add_channel(kind, ask, check=check)
    return a


def _raise(exc: BaseException) -> Callable[..., Any]:
    def fail(*args: Any) -> Any:
        raise exc

    return fail


# (what the plugin's `ask` does, the run's status)
ASKS = [
    (lambda person, request: "approve", "completed"),
    (lambda person, request: Defer(), "paused"),
    (_raise(RuntimeError("slack is down")), "failed"),
]
ASK_IDS = ["answers", "defers", "raises"]


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize(("reply", "status"), ASKS, ids=ASK_IDS)
async def test_the_plugin_asks(write, mode: str, form: str, reply: Callable[..., Any], status: str) -> None:
    seen: list[tuple[Person, AskRequest]] = []

    def slack(person: Person, request: AskRequest) -> Any:
        seen.append((person, request))
        return reply(person, request)

    a = _agent(write, form, variant(mode, slack))
    r = await a.run()
    assert r.status == status, r
    ((person, request),) = seen
    assert person == ONCALL  # the config with `$env.SLACK_TOKEN` filled in
    assert (request.to, request.question, request.key, request.run_id) == ("oncall", "Page the team?", KEY, r.run_id)
    if status == "completed":
        assert r.output == "approve"
    elif status == "paused":
        assert [(p.to, p.key) for p in r.pending] == [("oncall", KEY)]
        r2 = await a.resume(r.run_id, {KEY: "reject"})
        assert r2.output == "reject"
        assert len(seen) == 1  # an answer through `resume` does not ask again
    else:
        assert r.error is not None and r.error.kind == "host"
        assert "RuntimeError: slack is down" in r.error.message


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("with_ctx", [True, False], ids=["ctx-parameter", "current-call"])
async def test_the_plugin_sees_its_call(write, mode: str, form: str, with_ctx: bool) -> None:
    seen: list[tuple[CallContext | None, CallContext | None]] = []

    def with_param(person: Person, request: AskRequest, ctx: CallContext) -> Any:
        seen.append((ctx, agenz.current_call()))
        return "approve"

    def without(person: Person, request: AskRequest) -> Any:
        seen.append((None, agenz.current_call()))
        return "approve"

    a = _agent(write, form, variant(mode, with_param if with_ctx else without))
    r = await a.run()
    assert r.status == "completed", r
    ((ctx, current),) = seen
    assert current is not None
    if with_ctx:
        assert ctx is current
    assert (current.kind, current.name, current.step, current.run_id) == ("channel", "slack", "decide", r.run_id)


# (what `check` does, the ConfigError it causes; None: the check passes)
CHECKS = [
    (lambda person: None, None),
    (_raise(ValueError("`token` must start with xoxb-live")), "ask.oncall.slack: `token` must start with xoxb-live"),
    (_raise(ValueError("ask.oncall.slack: no such channel")), "ask.oncall.slack: no such channel"),
    (lambda person: asyncio.sleep(0), "ask.oncall.slack: `check` must be synchronous, but it returned an awaitable"),
]
CHECK_IDS = ["accepts", "rejects", "rejects-saying-where", "returns-an-awaitable"]


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize(("outcome", "error"), CHECKS, ids=CHECK_IDS)
async def test_check_runs_when_the_agent_is_sealed(
    write, form: str, outcome: Callable[..., Any], error: str | None
) -> None:
    checked: list[Person] = []

    def check(person: Person) -> Any:
        checked.append(person)
        return outcome(person)

    def seal() -> agenz.Agent:
        a = _agent(write, form, lambda person, request: "approve", check=check)
        assert checked == [] or form == "up-front"  # registering alone does not check
        a.check()
        return a

    if error is not None:
        with pytest.raises(ConfigError) as ei:
            seal()
        assert str(ei.value) == error
    else:
        a = seal()
        assert a.sealed
        r = await a.run()
        assert r.status == "completed" and r.output == "approve"
    assert checked == [ONCALL]  # once per person of the kind, with the resolved config


async def _async_check(person: Person) -> None:  # pragma: no cover - never called
    pass


@pytest.mark.parametrize("form", FORMS)
def test_an_async_check_is_refused_at_registration(write, form: str) -> None:
    with pytest.raises(TypeError, match="`check` must be synchronous"):
        _agent(write, form, lambda person, request: "approve", check=_async_check)


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("kind", ["sl-ack", "1slack", ""], ids=["dash", "digit-first", "empty"])
def test_the_kind_must_be_an_identifier(write, form: str, kind: str) -> None:
    with pytest.raises(ValueError, match="not a valid channel kind"):
        _agent(write, form, lambda person, request: "approve", kind=kind)


# (the plugin's kind, person handlers for `oncall` -> their reply, who answers
#  ("channel", "person", or None: nobody, the run pauses), the run's verdict,
#  missing channels)
WHO = [
    ("slack", {}, "channel", "approve", []),
    ("slack", {"oncall": "reject"}, "person", "reject", []),
    ("slack", {"oncall": Defer()}, "person", None, []),
    ("telegram", {}, None, None, ["oncall (slack)"]),
]
WHO_IDS = ["plugin-answers", "person-handler-wins", "deferring-person-handler-pauses", "plugin-of-another-kind"]


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize(("kind", "handlers", "answers", "verdict", "missing"), WHO, ids=WHO_IDS)
async def test_a_person_handler_wins_over_the_channel(
    write, form: str, kind: str, handlers: dict[str, Any], answers: str | None, verdict: str | None, missing: list
) -> None:
    called: list[str] = []

    def plugin(person: Person, request: AskRequest) -> Any:
        called.append("channel")
        return "approve"

    def handler(reply: Any) -> Callable[[AskRequest], Any]:
        def answer(request: AskRequest) -> Any:
            called.append("person")
            return reply

        return answer

    people = {n: handler(reply) for n, reply in handlers.items()}

    async def run() -> agenz.RunResult:
        return await _agent(write, form, plugin, kind=kind, people=people).run()

    if missing:
        with pytest.raises(RegistrationError) as ei:
            await run()
        assert ei.value.missing_channels == missing
        assert called == []
        return
    r = await run()
    assert called == [answers]
    if verdict is None:
        assert r.status == "paused" and [p.to for p in r.pending] == ["oncall"]
    else:
        assert r.status == "completed" and r.output == verdict


@pytest.mark.parametrize("form", [*FORMS, None], ids=[*FORMS, "no-plugin"])
async def test_an_http_plugin_replaces_the_built_in(write, form: str | None) -> None:
    """`signing_key` is no option of the built-in `http` channel. Loading checks no
    channel config, so the agent loads either way; the seal checks it against the plugins
    registered by then. A Python `http` plugin takes it and answers (no network); without
    one, the built-in rejects it."""
    seen: list[Person] = []

    def http(person: Person, request: AskRequest) -> Any:
        seen.append(person)
        return "approve"

    def check(person: Person) -> None:
        if "signing_key" not in person.config:
            raise ValueError("`signing_key` is required")

    if form is None:
        a = agenz.agent(write("http", HTTP_SIGNED))
        with pytest.raises(ConfigError, match=r"ask\.oncall\.http: unknown option `signing_key`"):
            await a.run()
        assert not a.sealed
        return
    a = _agent(write, form, http, check=check, kind="http", src=HTTP_SIGNED)
    r = await a.run()
    assert r.status == "completed" and r.output == "approve", r
    assert seen == [Person(name="oncall", channel="http", config={"url": "https://x.example/asks", "signing_key": "k"})]


class SlackChannel:
    """What a plugin package (`pip install agenz-slack`) exports: a plain class."""

    kind = "slack"

    def __init__(self, client: list[tuple[str, str]]) -> None:
        self.client = client  # stands in for an API client

    def check(self, person: Person) -> None:
        if not str(person.config.get("token", "")).startswith("xoxb-"):
            raise ValueError("`token` must be a bot token (xoxb-...)")

    async def ask(self, person: Person, request: AskRequest, ctx: CallContext) -> Any:
        await asyncio.sleep(0)
        self.client.append((person.config["channel"], f"{request.question} ({ctx.run_id})"))
        return Defer()  # the answer comes back through `resume` (a Slack interaction)


@pytest.mark.parametrize("how", ["add_channel", "up-front"])
async def test_a_packaged_plugin(write, how: str) -> None:
    posted: list[tuple[str, str]] = []
    plugin = SlackChannel(posted)
    assert isinstance(plugin, Channel)
    path = write("oncall", ONCALL_SLACK)
    if how == "up-front":
        a = agenz.agent(path, env=ENV, channels=[plugin])
    else:
        a = agenz.agent(path, env=ENV)
        a.add_channel(plugin)
    r = await a.run()
    assert r.status == "paused" and [p.to for p in r.pending] == ["oncall"]
    assert posted == [("#ops", f"Page the team? ({r.run_id})")]
    r2 = await a.resume(r.run_id, {KEY: "approve"})
    assert r2.output == "approve"

    with pytest.raises(ConfigError, match=r"ask\.oncall\.slack: `token` must be a bot token"):
        agenz.agent(path, env={"SLACK_TOKEN": "nope"}, channels=[SlackChannel([])])


def test_registering_a_kind_again_replaces_it(write) -> None:
    a = agenz.agent(write("oncall", ONCALL_SLACK), env=ENV)
    a.add_channel("slack", lambda person, request: "reject")
    a.add_channel("slack", lambda person, request: "approve")
    r = a.run_sync()
    assert r.output == "approve"


def test_registering_a_channel_after_sealing_raises(write) -> None:
    a = agenz.agent(write("oncall", ONCALL_SLACK), env=ENV, channels=[Plugin("slack", lambda p, r: "approve")])
    with pytest.raises(agenz.AgentError, match="sealed"):
        a.add_channel("telegram", lambda person, request: "approve")


SAY = """
name: incident
ask:
  oncall:
    slack: { channel: "#ops", token: $env.SLACK_TOKEN }
  lead: pause
steps:
  tell:
    say: { oncall: { message: "{{ $input }} is down.", metadata: { severity: 1 } } }
  note:
    say: { lead: "Paged oncall about {{ $input }}." }
"""


def _say_agent(write, form: str, say: Callable[..., Any] | None) -> agenz.Agent:
    """`SAY`, with a `slack` plugin whose `say` is `say` (none when `None`)."""
    ask = lambda person, request: Defer()  # noqa: E731
    path = write("say", SAY)
    plugin = Plugin("slack", ask)
    if say is not None:
        plugin.say = say
    if form == "up-front":
        return agenz.agent(path, env=ENV, channels=[plugin])
    a = agenz.agent(path, env=ENV)
    if form == "decorator":
        a.channel("slack", say=say)(ask)
    elif form == "object":
        a.add_channel(plugin)
    else:
        a.add_channel("slack", ask, say=say)
    return a


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("mode", ["sync", "async"])
async def test_a_plugin_says_it(write, form: str, mode: str) -> None:
    told: list[tuple[str, agenz.SayRequest]] = []
    a = _say_agent(write, form, variant(mode, lambda person, request: told.append((person.name, request))))
    events = await a.stream("billing").collect()
    assert [(e["to"], e["message"], e["hook"], e.get("metadata")) for e in events if e["type"] == "said"] == [
        ("oncall", "billing is down.", "after", {"severity": 1}),
        ("lead", "Paged oncall about billing.", "after", None),
    ]
    assert [(n, r.step, r.to, r.message, r.key, r.hook, r.metadata) for n, r in told] == [
        ("oncall", "tell", "oncall", "billing is down.", "tell#1.after.oncall", "after", {"severity": 1})
    ]


# (the plugin's `say`, the run's status)
@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize(
    ("say", "status"),
    [(None, "completed"), (_raise(RuntimeError("slack is down")), "failed")],
    ids=["no_say", "raises"],
)
async def test_a_plugin_without_say_or_failing(write, form: str, say: Any, status: str) -> None:
    r = await _say_agent(write, form, say).run("billing")
    assert r.status == status
    if status == "failed":
        assert r.error is not None and "slack is down" in r.error.message
