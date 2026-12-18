"""Plain data the runtime hands to the host: run results, ask requests, the people a
channel plugin asks, state views; and the protocols a host implements."""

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
    """One offered choice of an ask."""

    value: Any
    """What to answer with. For a sum variant with payload fields this is the variant
    name, and the answer is `{"<Variant>": {...payload}}`."""
    label: str
    description: str | None = None
    form: dict[str, Any] | None = None
    """JSON Schema of the payload form, for variants with payload fields."""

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
class AskRequest:
    """What an ask handler (and a person's `http` channel) receives, and what a paused run
    lists in `pending`."""

    ask_id: str
    """Stable id from the ask's position: `<step>.<field path>.ask`."""
    key: str
    """Key to answer by in `resume`: the ask id, plus `#<branch>` inside a fork."""
    run_id: str
    step: str
    to: str
    """Who is asked: `"caller"` (a plain `ask(...)`) or a name under `humans:`."""
    question: str
    choices: list[Choice]
    select: Literal["one", "many"]
    min: int
    max: int | None
    custom: bool
    answer_schema: dict[str, Any]
    """JSON Schema of a valid answer."""
    branch: int | None = None
    deadline_ms: int | None = None
    """When the ask times out (unix ms), if it has a timeout."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> AskRequest:
        return cls(
            ask_id=d["ask_id"],
            key=d["key"],
            run_id=d["run_id"],
            step=d["step"],
            to=d.get("to", ""),
            question=d.get("question", ""),
            choices=[Choice._from_dict(c) for c in d.get("choices", [])],
            select=d.get("select", "one"),
            min=d.get("min", 0),
            max=d.get("max"),
            custom=d.get("custom", False),
            answer_schema=d.get("answer_schema", {}),
            branch=d.get("branch"),
            deadline_ms=d.get("deadline_ms"),
        )

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {
            "ask_id": self.ask_id,
            "key": self.key,
            "run_id": self.run_id,
            "step": self.step,
            "to": self.to,
            "question": self.question,
            "choices": [c.to_dict() for c in self.choices],
            "select": self.select,
            "min": self.min,
            "custom": self.custom,
            "answer_schema": self.answer_schema,
        }
        if self.branch is not None:
            d["branch"] = self.branch
        if self.max is not None:
            d["max"] = self.max
        if self.deadline_ms is not None:
            d["deadline_ms"] = self.deadline_ms
        return d


@dataclass(frozen=True)
class Person:
    """A person declared under `humans:` with a channel, as a channel plugin sees them."""

    name: str
    """Their name under `humans:` (what `ask:<name>(...)` and `AskRequest.to` say)."""
    channel: str
    """The channel kind: the key under `humans.<name>` (`slack`, `http`, ...)."""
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
    how questions reach the people declared with `humans.<name>.<kind>`.

    - `kind`: the key it serves (an identifier); `http` replaces the built-in channel.
    - `ask(person, request[, ctx])`: put the question to `person` (a `Person`; the
      request is an `AskRequest`) and return the answer, or `Defer()` once it is
      delivered, when the answer comes back later through `resume`. Sync or `async`; a
      raised exception fails the step.
    - `check(person)` (optional, synchronous): runs once per person of this kind when the
      agent is sealed; raise (e.g. `ValueError("missing token")`) to reject their
      config, and sealing raises `ConfigError` naming `humans.<name>.<kind>`.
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
class RunMeta:
    steps: int
    visits: dict[str, int]
    active_time_ms: int
    usage: Usage
    stopped_by: str | None
    """`max_steps`, `loop:<step>`, `timeout:<step>`, `timeout:run`, `timeout:wall`,
    `cancelled`, or None."""

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> RunMeta:
        u = d.get("usage") or {}
        return cls(
            steps=d.get("steps", 0),
            visits=dict(d.get("visits") or {}),
            active_time_ms=d.get("active_time_ms", 0),
            usage=Usage(u.get("input_tokens", 0), u.get("output_tokens", 0), u.get("cost_usd")),
            stopped_by=d.get("stopped_by"),
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "steps": self.steps,
            "visits": dict(self.visits),
            "active_time_ms": self.active_time_ms,
            "usage": self.usage.to_dict(),
            "stopped_by": self.stopped_by,
        }


@dataclass(frozen=True)
class RunError:
    """Why a run failed (`RunResult.error`). Data, not an exception."""

    kind: str
    """`eval`, `host`, `gateway`, `timeout`, `limit`, `cancelled`, `invalid_output`,
    `invalid_answer`, `state`, `store` or `internal`."""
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
    output: dict[str, Any] | None = None
    """`completed` only: exactly the declared outputs."""
    partial: dict[str, Any] | None = None
    """`stopped` only: the declared outputs computable from the current state."""
    pending: list[AskRequest] = field(default_factory=list)
    """`paused` only: the outstanding asks."""
    error: RunError | None = None
    """`failed` only."""
    meta: RunMeta = field(default_factory=lambda: RunMeta(0, {}, 0, Usage(), None))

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
        return d


class StateView(Mapping[str, Any]):
    """The read-only view a `custom` step handler receives (D-21).

    Looks up a state field first, then a run input of the same name, so
    `state["customer_id"]` works for an input. `.state` and `.input` hold each part.
    """

    __slots__ = ("_input", "_run_id", "_state")

    def __init__(self, state: Mapping[str, Any], input: Mapping[str, Any], run_id: str | None = None) -> None:
        self._state = dict(state)
        self._input = dict(input)
        self._run_id = run_id

    @classmethod
    def _from_dict(cls, d: Mapping[str, Any]) -> StateView:
        return cls(d.get("state") or {}, d.get("input") or {}, d.get("run_id"))

    @property
    def state(self) -> Mapping[str, Any]:
        """Set state fields (unset fields are absent)."""
        return MappingProxyType(self._state)

    @property
    def input(self) -> Mapping[str, Any]:
        """Run inputs."""
        return MappingProxyType(self._input)

    @property
    def run_id(self) -> str | None:
        return self._run_id

    def __getitem__(self, key: str) -> Any:
        if key in self._state:
            return self._state[key]
        return self._input[key]

    def __iter__(self) -> Iterator[str]:
        yield from self._state
        yield from (k for k in self._input if k not in self._state)

    def __len__(self) -> int:
        return len(self._state.keys() | self._input.keys())

    def __contains__(self, key: object) -> bool:
        return key in self._state or key in self._input

    def __repr__(self) -> str:
        return f"StateView(state={self._state!r}, input={self._input!r})"


@runtime_checkable
class CheckpointStore(Protocol):
    """A checkpoint store implemented by the host (`agent(..., checkpoints=MyStore())`).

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
