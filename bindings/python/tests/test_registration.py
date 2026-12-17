"""Loading and the registration check (D-20, D-23)."""

from __future__ import annotations

from pathlib import Path

import pytest

import agenz
from agenz import AgentError, LoadError, RegistrationError

from .agents import MULTI, REFUND, TOOLS


def test_load_errors_list_diagnostics(write) -> None:
    path = write("bad", "agenz: 1\nname: bad\nsteps:\n  a:\n    type: nope\n")
    with pytest.raises(LoadError) as ei:
        agenz.agent(path)
    assert ei.value.diagnostics
    d = ei.value.diagnostics[0]
    assert {"code", "level", "message", "path"} <= set(d)
    assert isinstance(ei.value, AgentError)


def test_missing_file_is_a_load_error(tmp_path: Path) -> None:
    with pytest.raises(LoadError, match="cannot read"):
        agenz.agent(tmp_path / "missing.agenz.yaml")


def test_agent_metadata(write) -> None:
    a = agenz.agent(write("multi", MULTI))
    assert a.name == "needs-everything"
    assert a.requirements == {"tools": ["t1"], "handlers": ["h1"], "hooks": ["desk"], "adapters": ["proxy"]}
    assert not a.sealed
    assert isinstance(a.warnings, list)
    assert "needs-everything" in repr(a)


def test_check_lists_everything_missing(write) -> None:
    a = agenz.agent(write("multi", MULTI))  # no callbacks: loading succeeds
    with pytest.raises(RegistrationError) as ei:
        a.check()
    e = ei.value
    assert e.agent == "needs-everything"
    assert e.missing_tools == ["t1"]
    assert e.missing_handlers == ["h1"]
    assert e.missing_hooks == ["desk"]
    assert e.missing_adapters == ["proxy"]
    assert e.reserved_hooks == [] and e.signature_conflicts == []
    assert "missing tools: t1" in str(e)
    assert not a.sealed

    # A failed check does not seal: register the rest and check again.
    a.add_tool("t1", lambda: "x")
    a.add_handler("h1", lambda s: None)
    with pytest.raises(RegistrationError) as ei:
        a.check()
    assert ei.value.missing_tools == [] and ei.value.missing_hooks == ["desk"]
    a.add_hook("desk", lambda r: "go")
    a.add_llm("proxy", lambda r: "ok")
    a.check()
    assert a.sealed
    a.check()  # idempotent


async def test_first_run_checks_registration(write) -> None:
    a = agenz.agent(write("refund", REFUND))

    @a.tool("issue_refund")
    def issue_refund(order_id: str, amount: float) -> dict:
        return {"amount": amount, "refund_id": "r"}

    with pytest.raises(RegistrationError) as ei:
        await a.run(order_id="o", amount=1)
    assert ei.value.missing_hooks == ["desk"]
    with pytest.raises(RegistrationError):
        async for _ in a.stream(order_id="o", amount=1):
            pass


def test_registering_up_front_checks_immediately(write) -> None:
    path = write("multi", MULTI)
    with pytest.raises(RegistrationError) as ei:
        agenz.agent(path, tools={"t1": lambda: "x"})
    assert ei.value.missing_tools == []
    assert ei.value.missing_handlers == ["h1"]
    assert ei.value.missing_hooks == ["desk"]
    assert ei.value.missing_adapters == ["proxy"]

    a = agenz.agent(
        path,
        tools={"t1": lambda: "x"},
        handlers={"h1": lambda s: None},
        hooks={"desk": lambda r: "go"},
        llms={"proxy": lambda r: "ok"},
    )
    assert a.sealed


def test_registering_after_seal_raises(write) -> None:
    a = agenz.agent(write("multi", MULTI))
    a.add_tool("t1", lambda: "x")
    a.add_handler("h1", lambda s: None)
    a.add_hook("desk", lambda r: "go")
    a.add_llm("proxy", lambda r: "ok")
    a.check()
    with pytest.raises(AgentError, match="sealed"):
        a.add_tool("t2", lambda: "y")


@pytest.mark.parametrize("name", ["cli", "mock", "defer", "webhook"])
def test_builtin_hook_names_are_reserved(write, name: str) -> None:
    a = agenz.agent(write("refund", REFUND))
    with pytest.raises(RegistrationError) as ei:

        @a.human(name)
        def hook(req):  # pragma: no cover - never called
            return "Approve"

    assert ei.value.reserved_hooks == [name]
    with pytest.raises(RegistrationError) as ei:
        agenz.agent(write("refund2", REFUND), hooks={name: lambda r: "Approve"})
    assert ei.value.reserved_hooks == [name]


def test_tool_signatures_are_checked_against_the_contract(write) -> None:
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


def test_non_callable_is_rejected(write) -> None:
    a = agenz.agent(write("tools", TOOLS))
    with pytest.raises(TypeError):
        a.add_tool("lookup_invoice", 42)  # type: ignore[arg-type]


def test_agent_swarm_is_not_implemented() -> None:
    with pytest.raises(NotImplementedError):
        agenz.agent_swarm("a.yaml", "b.yaml")
