"""Plain data the runtime hands to the app: run results, the questions put to people,
the people a channel plugin asks, the state view a handler gets; and the protocols the
app implements."""

from __future__ import annotations

from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from types import MappingProxyType
from typing import Any, Literal, Protocol, runtime_checkable

__all__ = [
    "AskRequest",
    "Channel",
    "CheckpointStore",
    "Choice",
    "Confirm",
    "Person",
    "RunError",
    "RunMeta",
    "RunResult",
    "RunStatus",
    "StateView",
    "Usage",
]

RunStatus = Literal["running", "paused", "completed", "failed", "stopped"]
"""`running` is only seen in stored results of runs in flight (`get`, `wait`)."""


@dataclass(frozen=True)
class Choice:
    """One offered choice of a question."""

    value: Any
    """What to answer with. For a choice that carries fields this is its name, and the
    answer is `{"<name>": {...fields}}`."""
    label: str
    description: str | None = None
    form: dict[str, Any] | None = None
    """JSON Schema of the fields to fill in, for a choice that carries fields."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> Choice:
        return cls(value=d.get("value"), label=d.get("label", ""), description=d.get("description"), form=d.get("form"))

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"value": self.value, "label": self.label}
        if self.description is not None:
            d["description"] = self.description
        if self.form is not None:
            d["form"] = self.form
        return d


@dataclass(frozen=True)
class Confirm:
    """The tool call a confirmation is about (`tools.<name>.confirm`): answer `yes` to make
    the call, `no` to skip it."""

    tool: str
    input: Any
    """The arguments the tool would be called with."""


@dataclass(frozen=True)
class SayRequest:
    """What a `say:` hook (or a prompt's say tool) tells a person: what a channel
    plugin's `say` receives (and the body the `http` channel posts, with
    `"type": "say"`). Nothing is answered."""

    key: str
    """`<step>#<n>.<hook>.<person>`: the step, how many times it has run, the hook and who
    is told; the same on every delivery attempt of one message."""
    run_id: str
    step: str
    to: str
    """Who is told: a name from the agent's `ask:` block, or `user`."""
    message: str
    hook: str = "after"
    """When it is told: `before` (`say_before:`), `after` (`say:`), `edge` (a case's or
    `on_error`'s `say:`) or `tool` (a prompt's model called its say tool)."""
    metadata: Any = None
    """Data sent along with the message (`say: { lead: { message, metadata } }`)."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> SayRequest:
        return cls(
            key=d["key"],
            run_id=d["run_id"],
            step=d["step"],
            to=d.get("to", ""),
            message=d.get("message", ""),
            hook=d.get("hook", "after"),
            metadata=d.get("metadata"),
        )


@dataclass(frozen=True)
class AskRequest:
    """A question put to a person: what a person handler and a channel plugin receive (and
    the body the `http` channel posts), and what a paused run lists in `pending`."""

    ask_id: str
    """The ask's declaration in the agent."""
    key: str
    """What `resume` answers it by: the step name for an `ask:` step (`refund`);
    `<step>.<path>` for an inline `ask.<person>(...)` (`send.with.body`);
    `<step>.confirm` for a tool confirmation; `<key>@<person>` when several people are
    asked."""
    run_id: str
    step: str
    to: str
    """Who is asked: a name from the agent's `ask:` block, or `user`."""
    kind: Literal["ask", "confirm"]
    question: str
    choices: list[Choice]
    pick: Literal["one", "many"]
    min: int
    max: int | None
    allow_other: bool
    """Whether a free-text answer is allowed: `{"other": "..."}` (`pick: one`), or
    `{"picked": [...], "other": "..."}` (`pick: many`)."""
    answer_schema: dict[str, Any]
    """JSON Schema of a valid answer."""
    confirm: Confirm | None = None
    """`kind == "confirm"` only: the tool call to confirm."""
    deadline_ms: int | None = None
    """When the ask times out (unix ms), if it has a timeout."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> AskRequest:
        k = d.get("kind") or {"type": "ask"}
        confirm = Confirm(tool=k.get("tool", ""), input=k.get("input")) if k.get("type") == "confirm" else None
        return cls(
            ask_id=d["ask_id"],
            key=d["key"],
            run_id=d["run_id"],
            step=d["step"],
            to=d.get("to", ""),
            kind="confirm" if confirm is not None else "ask",
            question=d.get("question", ""),
            choices=[Choice._from_dict(c) for c in d.get("choices", [])],
            pick=d.get("pick", "one"),
            min=d.get("min", 0),
            max=d.get("max"),
            allow_other=d.get("allow_other", False),
            answer_schema=d.get("answer_schema", {}),
            confirm=confirm,
            deadline_ms=d.get("deadline_ms"),
        )

    def to_dict(self) -> dict[str, Any]:
        """The request as the engine writes it (`kind` is `{"type": ...}`)."""
        kind: dict[str, Any] = {"type": self.kind}
        if self.confirm is not None:
            kind.update(tool=self.confirm.tool, input=self.confirm.input)
        d: dict[str, Any] = {
            "ask_id": self.ask_id,
            "key": self.key,
            "run_id": self.run_id,
            "step": self.step,
            "to": self.to,
            "kind": kind,
            "question": self.question,
            "choices": [c.to_dict() for c in self.choices],
            "pick": self.pick,
            "min": self.min,
            "allow_other": self.allow_other,
            "answer_schema": self.answer_schema,
        }
        if self.max is not None:
            d["max"] = self.max
        if self.deadline_ms is not None:
            d["deadline_ms"] = self.deadline_ms
        return d


@dataclass(frozen=True)
class Person:
    """A person in the agent's `ask:` block with a channel, as a channel plugin sees them."""

    name: str
    """Their name in the `ask:` block (what `ask: <name>` and `AskRequest.to` say)."""
    channel: str
    """The channel kind: the key under `ask.<name>` (`slack`, `http`, ...)."""
    config: Any
    """The channel's config from the agent file, with `$env.X` filled in. It may hold
    secrets: do not log it."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> Person:
        return cls(name=d["name"], channel=d.get("channel") or "", config=d.get("config"))

    def to_dict(self) -> dict[str, Any]:
        return {"name": self.name, "channel": self.channel, "config": self.config}


@runtime_checkable
class Channel(Protocol):
    """A channel plugin (`agent.add_channel(plugin)`, `agent(..., channels=[plugin])`):
    how questions reach the people declared with `ask.<name>.<kind>`.

    - `kind`: the key it serves (an identifier); `http` replaces the built-in channel.
    - `ask(person, request[, ctx])`: put the question to `person` (a `Person`; the
      request is an `AskRequest`) and return the answer, or `Defer()` once it is
      delivered, when the answer comes back later through `resume`. Sync or `async`; a
      raised exception fails the step.
    - `check(person)` (optional, synchronous): runs once per person of this kind when the
      agent is sealed; raise (e.g. `ValueError("missing token")`) to reject their
      config, and sealing raises `ConfigError` naming `ask.<name>.<kind>`.
    - `say(person, request[, ctx])` (optional): tell `person` what a `say:` step says (the
      request is a `SayRequest`); nothing comes back. Sync or `async`; a raised exception
      fails the step. Without it the message reaches only the run's `said` event.
    """

    kind: str

    def ask(self, person: Person, request: AskRequest, /) -> Any: ...


@dataclass(frozen=True)
class Usage:
    """Token counts and cost, when the gateway reports them."""

    input_tokens: int = 0
    output_tokens: int = 0
    cost_usd: float | None = None

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"input_tokens": self.input_tokens, "output_tokens": self.output_tokens}
        if self.cost_usd is not None:
            d["cost_usd"] = self.cost_usd
        return d


@dataclass(frozen=True)
class Meta:
    """What a step tells about its result, beside it (`_meta`): how sure it is
    (`confidence`, from 0 to 1), and any other facts it added (`extra`)."""

    confidence: float = 1.0
    extra: dict[str, Any] = field(default_factory=dict)

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> Meta:
        extra = {k: v for k, v in d.items() if k != "confidence"}
        return cls(confidence=float(d.get("confidence", 1.0)), extra=extra)

    def to_dict(self) -> dict[str, Any]:
        return {"confidence": self.confidence, **self.extra}


@dataclass(frozen=True)
class RunMeta:
    steps: int
    """Step runs, all loops included."""
    runs: dict[str, int]
    """Runs per step (`$run.runs.<step>`)."""
    active_time_ms: int
    """Working time; waiting for people excluded."""
    usage: Usage
    stopped_by: str | None
    """Why the run stopped: `max_steps`, `timeout:<step>`, `timeout`, `wait_timeout`,
    `cancelled`; or `max_runs:<step>` when a completed run ended at that step's run
    limit. None otherwise."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> RunMeta:
        u = d.get("usage") or {}
        return cls(
            steps=d.get("steps", 0),
            runs=dict(d.get("runs") or {}),
            active_time_ms=d.get("active_time_ms", 0),
            usage=Usage(u.get("input_tokens", 0), u.get("output_tokens", 0), u.get("cost_usd")),
            stopped_by=d.get("stopped_by"),
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "steps": self.steps,
            "runs": dict(self.runs),
            "active_time_ms": self.active_time_ms,
            "usage": self.usage.to_dict(),
            "stopped_by": self.stopped_by,
        }


@dataclass(frozen=True)
class RunError:
    """Why a run failed (`RunResult.error`). Data, not an exception."""

    kind: str
    """`eval`, `host`, `gateway`, `timeout`, `limit`, `check`, `cancelled`,
    `invalid_output`, `invalid_answer`, `state`, `store` or `internal`."""
    message: str
    step: str | None = None

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"kind": self.kind, "message": self.message}
        if self.step is not None:
            d["step"] = self.step
        return d


@dataclass(frozen=True)
class RunResult:
    """What every way of running an agent ends in."""

    run_id: str
    agent: str
    status: RunStatus
    output: Any = None
    """`completed` only: the result of the last step that ran (a `return` step's value)."""
    partial: Any = None
    """`stopped` only: the current result when a limit stopped the run."""
    pending: list[AskRequest] = field(default_factory=list)
    """`paused` only: the open questions."""
    error: RunError | None = None
    """`failed` only."""
    meta: RunMeta = field(default_factory=lambda: RunMeta(0, {}, 0, Usage(), None))
    output_meta: Meta | None = None
    """With `output`: its `_meta` (how sure the last step is of it, and what it added)."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> RunResult:
        e = d.get("error")
        return cls(
            run_id=d["run_id"],
            agent=d.get("agent", ""),
            status=d["status"],
            output=d.get("output"),
            partial=d.get("partial"),
            pending=[AskRequest._from_dict(p) for p in d.get("pending", [])],
            error=RunError(e["kind"], e["message"], e.get("step")) if e else None,
            meta=RunMeta._from_dict(d.get("meta") or {}),
            output_meta=Meta._from_dict(d["output_meta"]) if d.get("output_meta") else None,
        )

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {"run_id": self.run_id, "agent": self.agent, "status": self.status}
        if self.output is not None:
            d["output"] = self.output
        if self.partial is not None:
            d["partial"] = self.partial
        if self.pending:
            d["pending"] = [p.to_dict() for p in self.pending]
        if self.error is not None:
            d["error"] = self.error.to_dict()
        d["meta"] = self.meta.to_dict()
        if self.output_meta is not None:
            d["output_meta"] = self.output_meta.to_dict()
        return d


class StateView(Mapping[str, Any]):
    """The read-only view of the run a `run:` handler gets beside its input.

    As a mapping it reads the state fields set so far (`state["invoice"]`: a step's
    result, under its name or `save:`). `.input` is the run's text (`$input`),
    `.context` its context (`$context`), `.run_id` its id.
    """

    __slots__ = ("_context", "_input", "_run_id", "_state")

    def __init__(
        self,
        state: Mapping[str, Any],
        input: str = "",
        context: Mapping[str, Any] | None = None,
        run_id: str | None = None,
    ) -> None:
        self._state = dict(state)
        self._input = input
        self._context = dict(context or {})
        self._run_id = run_id

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> StateView:
        return cls(d.get("state") or {}, d.get("input") or "", d.get("context") or {}, d.get("run_id"))

    @property
    def state(self) -> Mapping[str, Any]:
        """Set state fields (unset fields are absent)."""
        return MappingProxyType(self._state)

    @property
    def input(self) -> str:
        """The run's input text: what the user typed (`$run.input`)."""
        return self._input

    @property
    def context(self) -> Mapping[str, Any]:
        """The run's context (`$context`)."""
        return MappingProxyType(self._context)

    @property
    def run_id(self) -> str | None:
        return self._run_id

    def __getitem__(self, key: str) -> Any:
        return self._state[key]

    def __iter__(self) -> Iterator[str]:
        return iter(self._state)

    def __len__(self) -> int:
        return len(self._state)

    def __repr__(self) -> str:
        return f"StateView(state={self._state!r}, input={self._input!r}, context={self._context!r})"


@runtime_checkable
class CheckpointStore(Protocol):
    """A checkpoint store implemented by the app (`agent(..., checkpoints=MyStore())`).

    Methods may be sync or `async`. Checkpoints are JSON-shaped dicts; treat them as
    opaque except for `run_id`, `version`, `status` and `updated_at_ms`. `purge` and
    `list` are optional.
    """

    def load(self, run_id: str) -> Any:
        """Return the latest checkpoint dict of the run, or None."""
        ...

    def save(self, checkpoint: dict[str, Any], expected: int | None) -> Any:
        """Store `checkpoint` only if the stored version equals `expected` (None: the run
        must not exist yet). Return False on a version mismatch, else True or None."""
        ...
