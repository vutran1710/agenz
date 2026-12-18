"""`Defer`: what a person handler or channel plugin returns to pause the run.

The run is checkpointed and returns `status="paused"` with the request in `pending`;
the answer arrives later through `agent.resume(run_id, {key: answer})`. Returning the
class itself (`return Defer`) works too.
"""

from ._native import Defer

__all__ = ["Defer"]
