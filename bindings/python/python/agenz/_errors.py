"""Exceptions. Every one derives from `AgentError`.

A run that *fails* is not an exception: it returns a `RunResult` with
`status="failed"` and `error` set. Exceptions are for what prevents a run from
starting or resuming.
"""

from ._native import (
    AgentError,
    CheckpointStoreError,
    ConfigError,
    IncompatibleCheckpointError,
    InvalidAnswerError,
    InvalidInputError,
    LoadError,
    NotPausedError,
    RegistrationError,
    RunNotFoundError,
)

__all__ = [
    "AgentError",
    "CheckpointStoreError",
    "ConfigError",
    "IncompatibleCheckpointError",
    "InvalidAnswerError",
    "InvalidInputError",
    "LoadError",
    "NotPausedError",
    "RegistrationError",
    "RunNotFoundError",
]
