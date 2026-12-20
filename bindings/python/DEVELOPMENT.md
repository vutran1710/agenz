# Developing the Python binding

Requires Rust (workspace toolchain), Python ≥ 3.10 and `uv`.

```bash
cd bindings/python
uv venv .venv && source .venv/bin/activate
uv pip install maturin pytest pytest-asyncio
maturin develop                      # builds agenz._native into the venv (editable)
pytest                               # tests/ (asyncio_mode=auto, see pyproject.toml)

# Rust side (from the repository root)
cargo clippy -p agenz-py --all-targets
PYO3_PYTHON=$PWD/bindings/python/.venv/bin/python cargo test -p agenz-py
```

`maturin build --release` produces an abi3 wheel (CPython ≥ 3.10).

Tests:

- `tests/test_conformance.py`: the shared `conformance/` suite through the native runner,
  one pytest case per `*.test.yaml` file and one per `conformance/invalid` fixture (ids
  are file stems, or the folder's name for a fixture with prompt files).
- `tests/test_context.py`: `ctx=` and `current_call()` over callback kind x sync/async,
  parallel branches, `cancelled` polling, gateway attempts, `ctx` vs the signature check.
- `tests/test_callbacks.py`, `test_answers.py`: real Python tools, `run:` handlers,
  person handlers and custom gateways, each behaviour run with sync and async callbacks;
  answer shapes, confirmations, inline asks and invalid answers, answered immediately
  and through `resume`.
- `tests/test_people.py`: who answers an ask (a person handler, a person's `http`
  channel served by a local HTTP server, or nobody: the run pauses), names the agent does
  not declare, people declared `{}`, and channel kinds with no plugin.
- `tests/test_channels.py`: channel plugins in Python over every way to register one:
  answering, deferring, raising, `ctx`, `check`, precedence, replacing `http`.
- `tests/test_registration.py`, `test_errors.py`: loading, the registration check, what a
  tool function tells the model (docstring, type hints -> JSON Schema), and one case per
  error kind.
- `tests/test_lifecycle.py`: cancellation, streaming, sync twins, sqlite and host
  checkpoint stores, `get`/`wait`.
