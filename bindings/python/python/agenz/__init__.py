"""Agenz: run agents written as YAML, in-process.

```python
from agenz import agent, Defer

support = agent("support.agent.yaml", checkpoints="sqlite:///runs.db")

@support.tool("send_email")
async def send_email(to: str, body: str) -> dict:
    '''Email the customer.'''          # the description the model sees
    ...

result = await support.run("I was charged twice", context={"customer_id": "c1"})
```
"""

from ._agent import Agent, agent, agent_swarm
from ._context import CallContext, current_call
from ._defer import Defer
from ._errors import (
    AgentError,
    CheckpointStoreError,
    ConfigError,
    IncompatibleCheckpointError,
    InvalidAnswerError,
    LoadError,
    NotPausedError,
    RegistrationError,
    RunNotFoundError,
)
from ._native import __version__, run_tests
from ._stream import RunStream
from ._types import (
    AskRequest,
    Channel,
    CheckpointStore,
    Choice,
    Confirm,
    Meta,
    Person,
    RunError,
    RunMeta,
    RunResult,
    RunStatus,
    SayRequest,
    StateView,
    Usage,
)

__all__ = [
    "Agent",
    "AgentError",
    "AskRequest",
    "CallContext",
    "Channel",
    "CheckpointStore",
    "CheckpointStoreError",
    "Choice",
    "ConfigError",
    "Confirm",
    "Defer",
    "IncompatibleCheckpointError",
    "InvalidAnswerError",
    "LoadError",
    "Meta",
    "NotPausedError",
    "Person",
    "RegistrationError",
    "RunError",
    "RunMeta",
    "RunNotFoundError",
    "RunResult",
    "RunStatus",
    "RunStream",
    "SayRequest",
    "StateView",
    "Usage",
    "__version__",
    "agent",
    "agent_swarm",
    "current_call",
    "run_tests",
]
