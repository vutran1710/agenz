"""The context of a host callback's call (spec, "Host interface").

Declare a parameter named `ctx` on a tool, `run:` handler, person handler, custom gateway
or channel plugin to receive it, or call `current_call()` anywhere inside the callback (including code it
calls); both give the same `CallContext`:

```python
@support.tool("lookup_invoice")
async def lookup_invoice(invoice_id: str, ctx: CallContext) -> dict:
    headers = {"traceparent": ctx.traceparent} if ctx.traceparent else {}
    ...

def audit(event: str) -> None:
    call = current_call()          # None outside a callback
    log.info(event, run_id=call and call.run_id)
```

`ctx` is never part of a tool's input: the registration check ignores it.
"""

from ._native import CallContext, current_call

__all__ = ["CallContext", "current_call"]
