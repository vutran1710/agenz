"""`Agent.graph()`: the agent's flow as a Mermaid flowchart, from the loaded program."""

from __future__ import annotations

import pytest

import agenz

from .agents import PARALLEL, REFUND
from .test_channels import ENV, SAY


@pytest.mark.parametrize(
    ("src", "steps"),
    [
        (REFUND, ["review", "full_refund", "partial_refund", "refunded", "declined"]),
        (PARALLEL, ["start", "a", "b", "done"]),
        (SAY, ["tell", "note"]),
    ],
    ids=["refund", "parallel", "say"],
)
def test_graph_has_every_step_and_the_end(write, src: str, steps: list[str]) -> None:
    g = agenz.agent(write("g", src), env=ENV).graph()
    assert g.startswith("flowchart")
    for s in steps:
        assert f"s_{s}" in g
    assert "end_" in g
