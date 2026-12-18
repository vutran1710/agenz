"""Adapting app callbacks to the native callback protocol.

The native layer calls every callback on a worker thread and, when the call returns an
awaitable, runs it as a task on the event loop that started the run. Adapters here keep
a sync function sync and an async function async, so that split is preserved.

A callback that declares a parameter named `ctx` (passable by keyword) is registered
with `ctx=True`; the native layer then passes the call's `CallContext` as `ctx=`.
"""

from __future__ import annotations

import collections.abc
import dataclasses
import enum
import functools
import inspect
import types
import typing
from collections.abc import Awaitable, Callable, Mapping
from typing import Any, TypeVar

from ._types import AskRequest, Person, SayRequest, StateView

T = TypeVar("T")
U = TypeVar("U")


def is_async(fn: Callable[..., Any]) -> bool:
    if inspect.iscoroutinefunction(fn):
        return True
    call = getattr(fn, "__call__", None)  # noqa: B004 - async callable objects
    return call is not None and inspect.iscoroutinefunction(call)


async def _then(aw: Awaitable[Any], after: Callable[[Any], Any]) -> Any:
    return after(await aw)


def _signature(fn: Callable[..., Any]) -> inspect.Signature | None:
    """`fn`'s signature with string annotations evaluated where possible, or None."""
    try:
        return inspect.signature(fn, eval_str=True)
    except Exception:  # not introspectable, or an annotation that does not evaluate
        try:
            return inspect.signature(fn)
        except (TypeError, ValueError):
            return None


def takes_ctx(fn: Callable[..., Any]) -> bool:
    """Whether `fn` declares a `ctx` parameter that can be passed by keyword."""
    try:
        p = inspect.signature(fn).parameters.get("ctx")
    except (TypeError, ValueError):
        return False
    return p is not None and p.kind in (p.POSITIONAL_OR_KEYWORD, p.KEYWORD_ONLY)


def adapt(
    fn: Callable[..., Any], before: Callable[[Any], Any], after: Callable[[Any], Any] | None = None
) -> Callable[..., Any]:
    """`fn(before(arg), **kw)`, then `after(result)`; async iff `fn` is. `kw` is `ctx=`
    when the callback is registered to receive it."""
    return adapt_args(fn, lambda arg: (before(arg),), after)


def adapt_args(
    fn: Callable[..., Any], before: Callable[..., tuple[Any, ...]], after: Callable[[Any], Any] | None = None
) -> Callable[..., Any]:
    """`fn(*before(*args), **kw)`, then `after(result)`; async iff `fn` is."""
    post = after or (lambda r: r)
    if is_async(fn):

        async def call_async(*args: Any, **kw: Any) -> Any:
            return post(await fn(*before(*args), **kw))

        wrapper: Callable[..., Any] = call_async
    else:

        def call_sync(*args: Any, **kw: Any) -> Any:
            r = fn(*before(*args), **kw)
            if inspect.isawaitable(r):
                return _then(r, post)
            return post(r)

        wrapper = call_sync
    functools.update_wrapper(wrapper, fn)
    return wrapper


def _positional_count(fn: Callable[..., Any]) -> int | None:
    """How many positional arguments `fn` takes (not counting `ctx`); None for `*args`
    or when it cannot be told."""
    try:
        params = inspect.signature(fn).parameters.values()
    except (TypeError, ValueError):
        return None
    n = 0
    for p in params:
        if p.kind is p.VAR_POSITIONAL:
            return None
        if p.kind in (p.POSITIONAL_ONLY, p.POSITIONAL_OR_KEYWORD) and p.name != "ctx":
            n += 1
    return n


def handler(fn: Callable[..., Any]) -> Callable[..., Any]:
    """A `run:` handler: `fn(input, state[, ctx])`; `fn(input[, ctx])` when it takes one
    positional argument, `fn([ctx])` when it takes none. Its return value is the step's
    result."""
    n = _positional_count(fn)
    if n == 0:
        return adapt_args(fn, lambda input, view: ())
    if n == 1:
        return adapt_args(fn, lambda input, view: (input,))
    return adapt_args(fn, lambda input, view: (input, StateView._from_dict(view)))


def person(fn: Callable[..., Any]) -> Callable[..., Any]:
    """A person handler: `fn(request[, ctx])` returns the answer or `Defer()`."""
    return adapt(fn, AskRequest._from_dict)


def channel(fn: Callable[..., Any]) -> Callable[..., Any]:
    """A channel plugin's `ask(person, request[, ctx])`."""
    return adapt_args(fn, lambda person, request: (Person._from_dict(person), AskRequest._from_dict(request)))


def channel_say(fn: Callable[..., Any]) -> Callable[..., Any]:
    """A channel plugin's `say(person, request[, ctx])`."""
    return adapt_args(fn, lambda person, request: (Person._from_dict(person), SayRequest._from_dict(request)))


def channel_check(kind: str, fn: Callable[..., Any]) -> Callable[[Any], None]:
    """A channel plugin's `check(person)`: synchronous, raises to reject."""
    if is_async(fn):
        raise TypeError(f"channel `{kind}`: `check` must be synchronous (it runs when the agent is sealed)")

    def check(person: Any) -> None:
        r = fn(Person._from_dict(person))
        if inspect.isawaitable(r):
            if inspect.iscoroutine(r):
                r.close()
            raise TypeError("`check` must be synchronous, but it returned an awaitable")

    functools.update_wrapper(check, fn)
    return check


def llm(fn: Callable[..., Any]) -> Callable[..., Any]:
    return adapt(fn, lambda r: r, chat_response)


# -- tools -------------------------------------------------------------------------------


def tool_signature(fn: Callable[..., Any]) -> dict[str, Any]:
    """What the native layer is told about a tool function: its parameters (for the
    registration check), its docstring (`description`) and a JSON Schema of its keyword
    arguments from the type hints (`input_schema`). A `ctx` parameter receives the call
    context, not tool input, so it is in none of them."""
    doc = inspect.getdoc(fn)
    info: dict[str, Any] = {"description": doc.strip() if doc and doc.strip() else None}
    sig = _signature(fn)
    if sig is None:
        return info
    params: list[str] = []
    required: list[str] = []
    positional_only: list[str] = []
    var_kw = False
    ctx = takes_ctx(fn)
    properties: dict[str, Any] = {}
    for p in sig.parameters.values():
        if ctx and p.name == "ctx":
            continue
        if p.kind is p.VAR_KEYWORD:
            var_kw = True
        elif p.kind is p.VAR_POSITIONAL:
            continue
        elif p.kind is p.POSITIONAL_ONLY:
            if p.default is p.empty:
                positional_only.append(p.name)
        else:
            params.append(p.name)
            properties[p.name] = json_schema(p.annotation)
            if p.default is p.empty:
                required.append(p.name)
    schema: dict[str, Any] = {"type": "object", "properties": properties}
    if required:
        schema["required"] = list(required)
    if not var_kw:
        schema["additionalProperties"] = False
    info.update(
        params=params,
        required=required,
        positional_only=positional_only,
        var_kw=var_kw,
        ctx=ctx,
        input_schema=schema,
    )
    return info


_SCALARS: dict[Any, dict[str, Any]] = {
    str: {"type": "string"},
    bool: {"type": "boolean"},
    int: {"type": "integer"},
    float: {"type": "number"},
    type(None): {"type": "null"},
    None: {"type": "null"},
}
_ARRAYS = (list, tuple, set, frozenset, collections.abc.Sequence, collections.abc.Set, collections.abc.Iterable)
_OBJECTS = (dict, collections.abc.Mapping, collections.abc.MutableMapping)


def json_schema(tp: Any) -> dict[str, Any]:
    """A JSON Schema for a type hint; `{}` (anything) for what it cannot describe."""
    if tp is inspect.Parameter.empty or tp is Any or isinstance(tp, (str, typing.ForwardRef)):
        return {}
    try:
        scalar = _SCALARS.get(tp)
    except TypeError:  # unhashable
        return {}
    if scalar is not None:
        return dict(scalar)
    origin, args = typing.get_origin(tp), typing.get_args(tp)
    if origin is typing.Annotated:
        return json_schema(args[0])
    if origin is typing.Union or origin is types.UnionType:
        return {"anyOf": [json_schema(a) for a in args]}
    if origin is typing.Literal:
        return {"enum": list(args)}
    if tp in _ARRAYS or origin in _ARRAYS:
        s: dict[str, Any] = {"type": "array"}
        if args and not (origin is tuple and not (len(args) == 2 and args[1] is Ellipsis)):
            s["items"] = json_schema(args[0])
        return s
    if tp in _OBJECTS or origin in _OBJECTS:
        s = {"type": "object"}
        if len(args) == 2:
            s["additionalProperties"] = json_schema(args[1])
        return s
    if isinstance(tp, type) and issubclass(tp, enum.Enum):
        return {"enum": [m.value for m in tp]}
    if typing.is_typeddict(tp):
        hints = typing.get_type_hints(tp)
        required_keys = getattr(tp, "__required_keys__", set(hints))
        return _record({k: json_schema(v) for k, v in hints.items()}, [k for k in hints if k in required_keys])
    if isinstance(tp, type) and dataclasses.is_dataclass(tp):
        hints = typing.get_type_hints(tp)
        fields = dataclasses.fields(tp)
        return _record(
            {f.name: json_schema(hints.get(f.name, Any)) for f in fields},
            [
                f.name
                for f in fields
                if f.default is dataclasses.MISSING and f.default_factory is dataclasses.MISSING
            ],
        )
    return {}


def _record(properties: dict[str, Any], required: list[str]) -> dict[str, Any]:
    s: dict[str, Any] = {"type": "object", "properties": properties}
    if required:
        s["required"] = required
    return s


# -- custom gateways ---------------------------------------------------------------------

_FINISH = {"stop", "tool_calls", "length", "content_filter"}


def _text(text: str) -> dict[str, Any]:
    return {"role": "assistant", "parts": [{"type": "text", "text": text}]}


def _tool_call(tc: Mapping[str, Any], i: int) -> dict[str, Any]:
    return {
        "type": "tool_call",
        "id": str(tc.get("id") or f"call_{i}"),
        "name": tc["name"],
        "arguments": tc.get("arguments", {}),
    }


def chat_response(r: Any) -> dict[str, Any]:
    """Normalize what a custom gateway returns into the core's `ChatResponse` shape.

    Accepted: a string (the reply text); `{"text": ..., "tool_calls": [{id, name,
    arguments}], "usage": {...}, "finish": ..., "model": ...}`; or the full shape
    `{"message": {"role", "parts": [...]}, ...}` (`message` may also be a string or
    `{"role", "content": str}`).
    """
    if isinstance(r, str):
        return {"message": _text(r), "usage": None, "finish": "stop", "model": None}
    if not isinstance(r, Mapping):
        raise TypeError(f"a custom gateway must return a str or a dict, not {type(r).__name__}")
    msg = r.get("message")
    if msg is None:
        parts: list[dict[str, Any]] = []
        if r.get("text"):
            parts.append({"type": "text", "text": str(r["text"])})
        parts.extend(_tool_call(tc, i) for i, tc in enumerate(r.get("tool_calls") or []))
        msg = {"role": "assistant", "parts": parts}
    elif isinstance(msg, str):
        msg = _text(msg)
    elif isinstance(msg, Mapping) and "parts" not in msg:
        msg = {"role": msg.get("role", "assistant"), "parts": [{"type": "text", "text": str(msg.get("content") or "")}]}
    has_tools = any(p.get("type") == "tool_call" for p in msg.get("parts", []))
    finish: Any = r.get("finish") or ("tool_calls" if has_tools else "stop")
    if isinstance(finish, str) and finish not in _FINISH:
        finish = {"other": finish}
    usage = r.get("usage")
    if isinstance(usage, Mapping):
        usage = {
            "input_tokens": int(usage.get("input_tokens", 0)),
            "output_tokens": int(usage.get("output_tokens", 0)),
            **({"cost_usd": usage["cost_usd"]} if usage.get("cost_usd") is not None else {}),
        }
    return {"message": dict(msg), "usage": usage, "finish": finish, "model": r.get("model")}
