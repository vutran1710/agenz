//! Calling Python callables from the Tokio runtime.
//!
//! Every host callback goes through [`call`]:
//!
//! 1. On the Tokio blocking pool, attach to the interpreter and call the function inside a
//!    copy of the `contextvars.Context` captured when the run started, with the call's
//!    [`CallContext`] set in `agenz.current_call` (and passed as `ctx=` to callbacks
//!    that declare it). A sync callback does its work right there; its result is
//!    converted while still attached.
//! 2. If the call returned an awaitable (an `async def`, or a sync function returning a
//!    coroutine), it is scheduled with `asyncio.run_coroutine_threadsafe` on the event
//!    loop that started the run, and a done-callback sends the converted result back
//!    through a oneshot channel. Nothing holds the GIL while the core awaits it.
//! 3. When the engine cancels the call (`Cx.cancel`: step timeout, run cancellation,
//!    a sibling branch failing) or drops it, the concurrent future is cancelled, which
//!    cancels the asyncio task (`task.cancel()`). A sync callback cannot be interrupted:
//!    the engine gets `Cancelled` right away and the thread's eventual result is dropped.

use std::sync::{Arc, Mutex};

use agenz::CancellationToken;
use agenz::model::Value;
use pyo3::exceptions::PyBaseException;
use pyo3::exceptions::{PyConnectionError, PyTimeoutError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyCFunction, PyDict, PyTuple};
use pyo3_async_runtimes::TaskLocals;
use tokio::sync::oneshot;

use crate::context::{CallContext, current_var};
use crate::runtime;

/// What a callback receives.
pub(crate) enum Args {
    /// A JSON object is passed as keyword arguments; anything else as one positional.
    Splat(Value),
    /// One positional argument.
    One(Value),
    /// Positional arguments.
    Many(Vec<Value>),
}

/// Converts a callback's return value, while attached.
pub(crate) type Convert<T> = fn(&Bound<'_, PyAny>) -> Result<T, String>;

/// Why a callback did not produce a usable value.
#[derive(Debug)]
pub(crate) enum CallError {
    /// Cancelled by the engine, or the coroutine was cancelled.
    Cancelled,
    /// The callback raised.
    Raised(Raised),
    /// It returned a value that cannot be used (the message says why).
    Invalid(String),
    /// The binding could not run it (e.g. no event loop for a coroutine).
    Internal(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RaisedKind {
    Timeout,
    Connection,
    Other,
}

/// A Python exception raised by a callback, flattened while attached.
#[derive(Debug)]
pub(crate) struct Raised {
    /// `"<Type>: <message>"`.
    pub message: String,
    pub kind: RaisedKind,
    /// An HTTP status from a `status_code` or `status` attribute, if any.
    pub status: Option<u16>,
}

static ISAWAITABLE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static ISCOROUTINE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static RUN_THREADSAFE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static WAIT_FOR: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static CANCELLED_ERROR: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static COPY_CONTEXT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

fn import<'py>(
    cell: &'static PyOnceLock<Py<PyAny>>,
    py: Python<'py>,
    module: &str,
    attr: &str,
) -> PyResult<Bound<'py, PyAny>> {
    cell.import(py, module, attr).cloned()
}

/// Flatten an exception instance.
pub(crate) fn raised_from(exc: &Bound<'_, PyAny>) -> CallError {
    let py = exc.py();
    if let Ok(cancelled) = import(&CANCELLED_ERROR, py, "asyncio", "CancelledError")
        && exc.is_instance(&cancelled).unwrap_or(false)
    {
        return CallError::Cancelled;
    }
    let type_name = exc.get_type().name().map(|n| n.to_string()).unwrap_or_else(|_| "Exception".into());
    let text = exc.str().map(|s| s.to_string()).unwrap_or_default();
    let message = if text.is_empty() { type_name } else { format!("{type_name}: {text}") };
    let kind = if exc.is_instance_of::<PyTimeoutError>() {
        RaisedKind::Timeout
    } else if exc.is_instance_of::<PyConnectionError>() {
        RaisedKind::Connection
    } else {
        RaisedKind::Other
    };
    let status = ["status_code", "status"]
        .iter()
        .find_map(|a| exc.getattr_opt(*a).ok().flatten().and_then(|v| v.extract::<u16>().ok()));
    CallError::Raised(Raised { message, kind, status })
}

fn raised(py: Python<'_>, e: PyErr) -> CallError {
    let v: Bound<'_, PyBaseException> = e.value(py).clone();
    raised_from(v.as_any())
}

fn build_args<'py>(py: Python<'py>, args: &Args) -> PyResult<(Bound<'py, PyTuple>, Bound<'py, PyDict>)> {
    match args {
        Args::Splat(Value::Object(_)) | Args::Splat(Value::Null) => {
            let kwargs = match args {
                Args::Splat(v @ Value::Object(_)) => pythonize::pythonize(py, v)?.cast_into::<PyDict>()?,
                _ => PyDict::new(py),
            };
            Ok((PyTuple::empty(py), kwargs))
        }
        Args::Splat(v) | Args::One(v) => Ok((PyTuple::new(py, [pythonize::pythonize(py, v)?])?, PyDict::new(py))),
        Args::Many(vs) => {
            let items = vs.iter().map(|v| pythonize::pythonize(py, v)).collect::<Result<Vec<_>, _>>()?;
            Ok((PyTuple::new(py, items)?, PyDict::new(py)))
        }
    }
}

/// A fresh copy of the run's context (so callbacks see the caller's contextvars and
/// cannot leak changes into each other), with `agenz.current_call` set to `call`.
fn call_context<'py>(
    py: Python<'py>,
    locals: Option<&TaskLocals>,
    call: Option<&Bound<'py, CallContext>>,
) -> PyResult<Bound<'py, PyAny>> {
    let base = locals.map(|l| l.context(py)).filter(|c| !c.is_none());
    let ctx = match base {
        Some(c) => c.call_method0("copy")?,
        None => import(&COPY_CONTEXT, py, "contextvars", "copy_context")?.call0()?,
    };
    if let Some(call) = call {
        ctx.call_method1("run", (current_var(py)?.getattr("set")?, call))?;
    }
    Ok(ctx)
}

enum Started<T> {
    Ready(Result<T, CallError>),
    /// A `concurrent.futures.Future` for the coroutine running on the event loop.
    Pending(Py<PyAny>),
}

fn finished<T>(fut: &Bound<'_, PyAny>, convert: Convert<T>) -> Result<T, CallError> {
    let py = fut.py();
    if fut.call_method0("cancelled").and_then(|c| c.is_truthy()).unwrap_or(false) {
        return Err(CallError::Cancelled);
    }
    match fut.call_method0("exception") {
        Ok(e) if !e.is_none() => Err(raised_from(&e)),
        Ok(_) => match fut.call_method0("result") {
            Ok(v) => convert(&v).map_err(CallError::Invalid),
            Err(e) => Err(raised(py, e)),
        },
        Err(e) => Err(raised(py, e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn start<T: Send + 'static>(
    py: Python<'_>,
    func: &Py<PyAny>,
    args: &Args,
    locals: Option<&TaskLocals>,
    call: Option<CallContext>,
    pass_ctx: bool,
    convert: Convert<T>,
    tx: oneshot::Sender<Result<T, CallError>>,
) -> Started<T> {
    let prepared = build_args(py, args).and_then(|(a, kw)| {
        let call = call.map(|c| Bound::new(py, c)).transpose()?;
        if let Some(c) = call.as_ref().filter(|_| pass_ctx) {
            kw.set_item("ctx", c)?;
        }
        Ok((a, kw, call_context(py, locals, call.as_ref())?))
    });
    let (pargs, kwargs, ctx) = match prepared {
        Ok(p) => p,
        Err(e) => return Started::Ready(Err(CallError::Internal(format!("cannot prepare the call: {e}")))),
    };
    let f = func.bind(py);
    let mut all: Vec<Bound<'_, PyAny>> = Vec::with_capacity(pargs.len() + 1);
    all.push(f.clone());
    all.extend(pargs.iter());
    let ret = PyTuple::new(py, all).and_then(|t| ctx.call_method("run", t, Some(&kwargs)));
    let ret = match ret {
        Ok(r) => r,
        Err(e) => return Started::Ready(Err(raised(py, e))),
    };
    let awaitable = import(&ISAWAITABLE, py, "inspect", "isawaitable")
        .and_then(|f| f.call1((&ret,)))
        .and_then(|b| b.is_truthy())
        .unwrap_or(false);
    if !awaitable {
        return Started::Ready(convert(&ret).map_err(CallError::Invalid));
    }
    match schedule(py, ret, locals, &ctx, convert, tx) {
        Ok(fut) => Started::Pending(fut),
        Err(e) => Started::Ready(Err(e)),
    }
}

fn schedule<'py, T: Send + 'static>(
    py: Python<'py>,
    aw: Bound<'py, PyAny>,
    locals: Option<&TaskLocals>,
    ctx: &Bound<'py, PyAny>,
    convert: Convert<T>,
    tx: oneshot::Sender<Result<T, CallError>>,
) -> Result<Py<PyAny>, CallError> {
    let is_coro = import(&ISCOROUTINE, py, "asyncio", "iscoroutine")
        .and_then(|f| f.call1((&aw,)))
        .and_then(|b| b.is_truthy())
        .unwrap_or(false);
    let close = |c: &Bound<'py, PyAny>| {
        if is_coro {
            let _ = c.call_method0("close");
        }
    };
    let Some(locals) = locals else {
        close(&aw);
        return Err(CallError::Internal(
            "the callback returned an awaitable, but the run has no asyncio event loop".into(),
        ));
    };
    let internal = |e: PyErr| CallError::Internal(format!("cannot schedule the coroutine: {e}"));
    let coro = if is_coro {
        aw.clone()
    } else {
        // Any awaitable: `wait_for(aw, None)` is a coroutine that awaits it.
        import(&WAIT_FOR, py, "asyncio", "wait_for").and_then(|w| w.call1((&aw, py.None()))).map_err(internal)?
    };
    let run_threadsafe = import(&RUN_THREADSAFE, py, "asyncio", "run_coroutine_threadsafe").map_err(internal)?;
    // Scheduled from inside `ctx`, so the task runs in a copy of it (current_call set).
    let fut = ctx.call_method1("run", (run_threadsafe, &coro, locals.event_loop(py)));
    let fut = match fut {
        Ok(f) => f,
        Err(e) => {
            close(&coro);
            return Err(internal(e));
        }
    };
    let tx = Mutex::new(Some(tx));
    let done =
        PyCFunction::new_closure(py, None, None, move |a: &Bound<'_, PyTuple>, _k: Option<&Bound<'_, PyDict>>| {
            let res = match a.get_item(0) {
                Ok(f) => finished(&f, convert),
                Err(e) => Err(CallError::Internal(e.to_string())),
            };
            if let Some(tx) = tx.lock().ok().and_then(|mut g| g.take()) {
                let _ = tx.send(res);
            }
        })
        .map_err(internal)?;
    fut.call_method1("add_done_callback", (done,)).map_err(internal)?;
    Ok(fut.unbind())
}

/// Cancel a scheduled coroutine (its concurrent future), off the async workers.
fn cancel_future(fut: Py<PyAny>) {
    runtime().spawn_blocking(move || {
        Python::attach(|py| {
            let _ = fut.bind(py).call_method0("cancel");
        })
    });
}

/// Cancels a still-running coroutine when the waiting future is dropped (the engine
/// abandoned the call, or a per-attempt timeout dropped it).
struct Pending(Option<Py<PyAny>>);

impl Pending {
    fn disarm(&mut self) {
        // Dropping a `Py` while detached defers the decref to PyO3's pool.
        self.0.take();
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            cancel_future(f);
        }
    }
}

/// A callback and how to call it.
pub(crate) struct Callback {
    pub func: Arc<Py<PyAny>>,
    /// Pass the [`CallContext`] as the keyword argument `ctx`.
    pub ctx: bool,
}

impl Callback {
    /// A function called without a call context (checkpoint store methods).
    pub fn plain(func: Arc<Py<PyAny>>) -> Self {
        Callback { func, ctx: false }
    }
}

/// Call `cb` with `args` and convert its result; see the module docs. `context` is the
/// host callback's call context (None for checkpoint store calls, which are never
/// cancelled).
pub(crate) async fn call<T: Send + 'static>(
    cb: Callback,
    args: Args,
    locals: Option<TaskLocals>,
    context: Option<CallContext>,
    convert: Convert<T>,
) -> Result<T, CallError> {
    let cancel: CancellationToken = context.as_ref().map(|c| c.token().clone()).unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(CallError::Cancelled);
    }
    let (tx, rx) = oneshot::channel::<Result<T, CallError>>();
    let mut started = runtime().spawn_blocking(move || {
        Python::attach(|py| start(py, &cb.func, &args, locals.as_ref(), context, cb.ctx, convert, tx))
    });
    let started = tokio::select! {
        biased;
        r = &mut started => r,
        _ = cancel.cancelled() => {
            // If the call turns out to be a coroutine, cancel it as soon as it exists.
            runtime().spawn(async move {
                if let Ok(Started::Pending(f)) = started.await {
                    cancel_future(f);
                }
            });
            return Err(CallError::Cancelled);
        }
    };
    match started {
        Err(e) => Err(CallError::Internal(format!("callback thread failed: {e}"))),
        Ok(Started::Ready(r)) => r,
        Ok(Started::Pending(fut)) => {
            let mut guard = Pending(Some(fut));
            tokio::select! {
                biased;
                r = rx => {
                    guard.disarm();
                    r.unwrap_or(Err(CallError::Cancelled))
                }
                _ = cancel.cancelled() => Err(CallError::Cancelled),
            }
        }
    }
}
