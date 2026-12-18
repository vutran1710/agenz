"""Loading and the registration check (D-20), and what a tool function tells the model.
Names the app answers for are covered in `test_people.py`."""

from __future__ import annotations

import dataclasses
import enum
from pathlib import Path
from typing import Annotated, Any, Literal, Optional, TypedDict, Union

import pytest

import agenz
from agenz import AgentError, CallContext, LoadError, RegistrationError, _callbacks

from .agents import ECHO_JSON, MULTI, REFUND, TOOLS


def test_load_errors_list_diagnostics(write) -> None:
    path = write("bad", "name: bad\nsteps:\n  a:\n    tool: nope\n")
    with pytest.raises(LoadError) as ei:
        agenz.agent(path)
    assert ei.value.diagnostics
    d = ei.value.diagnostics[0]
    assert {"code", "level", "message", "path"} <= set(d)
    assert d["code"] == "UnknownTool" and d["path"] == "steps.a.tool"
    assert isinstance(ei.value, AgentError)


def test_missing_file_is_a_load_error(tmp_path: Path) -> None:
    with pytest.raises(LoadError, match="cannot read"):
        agenz.agent(tmp_path / "missing.agent.yaml")


def test_a_folder_means_its_agent_yaml(tmp_path: Path) -> None:
    folder = tmp_path / "greeter"
    (folder / "prompts").mkdir(parents=True)
    (folder / "agent.yaml").write_text(
        "name: greeter\n"
        "gateways: { proxy: { type: custom } }\n"
        "models: { main: { use: m, via: proxy } }\n"
        "steps:\n  greet: {}\n"
    )
    (folder / "prompts" / "greet.md").write_text("Say hi to {{ $input }}")
    seen: list[str] = []

    def proxy(request: dict) -> str:
        seen.append(request["messages"][-1]["parts"][0]["text"])
        return "hi"

    a = agenz.agent(folder, llms={"proxy": proxy})
    assert a.name == "greeter" and a.path == str(folder / "agent.yaml")
    assert a.run_sync("Ada").output == "hi"
    assert seen == ["Say hi to Ada"]  # the prompt file beside the agent


def test_agent_metadata(write) -> None:
    a = agenz.agent(write("multi", MULTI))
    assert a.name == "needs-everything"
    assert a.requirements == {"tools": ["t1"], "handlers": ["h1"], "people": ["desk"], "gateways": ["proxy"]}
    assert list(a.requirements) == ["tools", "handlers", "people", "gateways"]
    assert a.people == {"desk": "app"}
    assert not a.sealed
    assert isinstance(a.warnings, list)
    assert "needs-everything" in repr(a)
    assert agenz.agent(write("refund", REFUND)).people == {"user": "pause"}  # no `ask:` block


def test_check_lists_everything_missing(write) -> None:
    a = agenz.agent(write("multi", MULTI))  # no callbacks: loading succeeds
    with pytest.raises(RegistrationError) as ei:
        a.check()
    e = ei.value
    assert e.agent == "needs-everything"
    assert e.missing_tools == ["t1"]
    assert e.missing_handlers == ["h1"]
    assert e.missing_gateways == ["proxy"]
    assert e.missing_people == ["desk"]
    assert e.missing_channels == [] and e.unknown_people == [] and e.signature_conflicts == []
    assert "missing tools: t1" in str(e)
    assert not a.sealed

    # A failed check does not seal: register the rest and check again.
    a.add_tool("t1", lambda: "x")
    a.add_handler("h1", lambda input, state: None)
    with pytest.raises(RegistrationError) as ei:
        a.check()
    assert ei.value.missing_tools == [] and ei.value.missing_handlers == []
    assert ei.value.missing_gateways == ["proxy"] and ei.value.missing_people == ["desk"]
    a.add_llm("proxy", lambda r: "ok")
    a.add_person("desk", lambda r: "go")
    a.check()
    assert a.sealed
    a.check()  # idempotent


async def test_first_run_checks_registration(write) -> None:
    a = agenz.agent(write("refund", REFUND))

    @a.person("user")
    def user(req):  # pragma: no cover - never called
        return "approve"

    with pytest.raises(RegistrationError) as ei:
        await a.run("refund", context={"order": "o", "amount": 1})
    assert ei.value.missing_tools == ["issue_refund"]
    with pytest.raises(RegistrationError):
        async for _ in a.stream("refund"):
            pass


def test_registering_up_front_checks_immediately(write) -> None:
    path = write("multi", MULTI)
    with pytest.raises(RegistrationError) as ei:
        agenz.agent(path, tools={"t1": lambda: "x"})
    assert ei.value.missing_tools == []
    assert ei.value.missing_handlers == ["h1"]
    assert ei.value.missing_gateways == ["proxy"]
    assert ei.value.missing_people == ["desk"]

    a = agenz.agent(
        path,
        tools={"t1": lambda: "x"},
        handlers={"h1": lambda input, state: None},
        people={"desk": lambda r: "go"},
        llms={"proxy": lambda r: "ok"},
    )
    assert a.sealed


def test_registering_after_seal_raises(write) -> None:
    a = agenz.agent(write("multi", MULTI))
    a.add_tool("t1", lambda: "x")
    a.add_handler("h1", lambda input, state: None)
    a.add_person("desk", lambda r: "go")
    a.add_llm("proxy", lambda r: "ok")
    a.check()
    with pytest.raises(AgentError, match="sealed"):
        a.add_tool("t2", lambda: "y")
    with pytest.raises(AgentError, match="sealed"):
        a.add_person("user", lambda r: "go")


def test_tool_signatures_are_checked_against_the_input_type(write) -> None:
    path = write("tools", TOOLS)
    a = agenz.agent(path)

    @a.tool("lookup_invoice")
    def lookup(invoice_id: str, verbose: bool) -> dict:  # no `include_lines`, extra `verbose`
        return {}

    @a.tool("annotate")
    def annotate(status: str, /, amount: float) -> str:  # positional-only
        return ""

    with pytest.raises(RegistrationError) as ei:
        a.check()
    conflicts = ei.value.signature_conflicts
    assert any("lookup_invoice" in c and "include_lines" in c for c in conflicts), conflicts
    assert any("lookup_invoice" in c and "verbose" in c for c in conflicts), conflicts
    assert any("annotate" in c and "positional-only" in c for c in conflicts), conflicts
    assert ei.value.missing_tools == []

    # **kwargs and defaults are fine.
    ok = agenz.agent(
        path,
        tools={
            "lookup_invoice": lambda invoice_id, extra=None, **rest: {},
            "annotate": lambda **kw: "",
        },
    )
    assert ok.sealed


def test_tools_without_an_input_type_are_not_checked(write) -> None:
    a = agenz.agent(write("echo", ECHO_JSON), tools={"echo": lambda something_else, more: None})
    assert a.sealed


def test_non_callable_is_rejected(write) -> None:
    a = agenz.agent(write("tools", TOOLS))
    with pytest.raises(TypeError):
        a.add_tool("lookup_invoice", 42)  # type: ignore[arg-type]


def test_agent_swarm_is_not_implemented() -> None:
    with pytest.raises(NotImplementedError):
        agenz.agent_swarm("a.yaml", "b.yaml")


# -- what a tool function tells the model ---------------------------------------------------


async def _send_email(to: str, body: str, cc: list[str] | None = None) -> dict:
    """Email the customer.

    Long details stay in the description too."""
    return {}


def _with_ctx(order_id: str, ctx: CallContext) -> dict:
    return {}


def _kwargs(query: str, **rest: Any) -> dict:
    return {}


def _untyped(a, b=1):  # type: ignore[no-untyped-def]
    return {}


SIGNATURES = [
    (
        _send_email,
        "Email the customer.\n\nLong details stay in the description too.",
        {
            "type": "object",
            "properties": {
                "to": {"type": "string"},
                "body": {"type": "string"},
                "cc": {"anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "null"}]},
            },
            "required": ["to", "body"],
            "additionalProperties": False,
        },
    ),
    (
        _with_ctx,
        None,
        {
            "type": "object",
            "properties": {"order_id": {"type": "string"}},
            "required": ["order_id"],
            "additionalProperties": False,
        },
    ),
    (_kwargs, None, {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
    (
        _untyped,
        None,
        {"type": "object", "properties": {"a": {}, "b": {}}, "required": ["a"], "additionalProperties": False},
    ),
    (lambda: None, None, {"type": "object", "properties": {}, "additionalProperties": False}),
]


@pytest.mark.parametrize(
    ("fn", "description", "schema"), SIGNATURES, ids=["docstring-and-hints", "ctx", "kwargs", "untyped", "no-params"]
)
def test_a_tool_function_describes_itself(fn: Any, description: str | None, schema: dict) -> None:
    info = _callbacks.tool_signature(fn)
    assert info["description"] == description
    assert info["input_schema"] == schema
    assert "ctx" not in info["params"]


def test_a_builtin_tool_has_no_signature() -> None:
    info = _callbacks.tool_signature(max)  # no introspectable signature
    assert "params" not in info and "input_schema" not in info
    assert info["description"]  # its docstring


class _Color(enum.Enum):
    RED = "red"
    BLUE = "blue"


class _Point(TypedDict):
    x: float
    y: float


@dataclasses.dataclass
class _Line:
    start: _Point
    label: str = ""


HINTS = [
    (str, {"type": "string"}),
    (int, {"type": "integer"}),
    (float, {"type": "number"}),
    (bool, {"type": "boolean"}),
    (type(None), {"type": "null"}),
    (Any, {}),
    (list, {"type": "array"}),
    (list[int], {"type": "array", "items": {"type": "integer"}}),
    (tuple[str, ...], {"type": "array", "items": {"type": "string"}}),
    (tuple[str, int], {"type": "array"}),
    (set[str], {"type": "array", "items": {"type": "string"}}),
    (dict, {"type": "object"}),
    (dict[str, int], {"type": "object", "additionalProperties": {"type": "integer"}}),
    (Optional[int], {"anyOf": [{"type": "integer"}, {"type": "null"}]}),  # noqa: UP045
    (Union[int, str], {"anyOf": [{"type": "integer"}, {"type": "string"}]}),  # noqa: UP007
    (int | str, {"anyOf": [{"type": "integer"}, {"type": "string"}]}),
    (Literal["a", "b"], {"enum": ["a", "b"]}),
    (Annotated[int, "meta"], {"type": "integer"}),
    (_Color, {"enum": ["red", "blue"]}),
    (
        _Point,
        {"type": "object", "properties": {"x": {"type": "number"}, "y": {"type": "number"}}, "required": ["x", "y"]},
    ),
    (
        _Line,
        {
            "type": "object",
            "properties": {
                "start": {
                    "type": "object",
                    "properties": {"x": {"type": "number"}, "y": {"type": "number"}},
                    "required": ["x", "y"],
                },
                "label": {"type": "string"},
            },
            "required": ["start"],
        },
    ),
    (object, {}),
    ("NotEvaluated", {}),
]


@pytest.mark.parametrize(("hint", "schema"), HINTS, ids=[str(i) for i in range(len(HINTS))])
def test_type_hints_to_json_schema(hint: Any, schema: dict) -> None:
    assert _callbacks.json_schema(hint) == schema


@pytest.mark.parametrize("how", ["decorator", "add_tool"])
async def test_explicit_description_and_schema_win(write, how: str) -> None:
    """`description=` and `input_schema=` override the docstring and the hints (they are
    what the model sees for a tool the file does not describe); the tool still runs."""
    a = agenz.agent(write("echo", ECHO_JSON))
    schema = {"type": "object", "properties": {"value": {}}}

    def echo(value: Any) -> Any:
        """Docstring."""
        return value

    if how == "decorator":
        a.tool("echo", description="Echo it back.", input_schema=schema)(echo)
    else:
        a.add_tool("echo", echo, description="Echo it back.", input_schema=schema)
    r = await a.run(context={"value": 7})
    assert r.output == 7
    with pytest.raises(TypeError, match="input_schema"):
        a2 = agenz.agent(write("echo2", ECHO_JSON))
        a2.add_tool("echo", echo, input_schema=["not", "a", "schema"])  # type: ignore[arg-type]
