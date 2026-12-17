# Example: support agent

`support.agenz.yaml` classifies a message and drafts an answer with tool use. It
critiques the draft in a bounded loop, then asks a person whether to send it, reject it
or escalate it.

```bash
agenz validate examples/support/support.agenz.yaml      # needs OPENROUTER_API_KEY, or --lenient-env
agenz graph    examples/support/support.agenz.yaml      # Mermaid flowchart
agenz test     examples/support/tests                     # mocked models, tools and answers

# Interactive run: models and tools are mocked; the `ask` is prompted in the terminal.
agenz run examples/support/support.agenz.yaml --mocks examples/support/mocks.yaml \
    -i message="I was charged twice" -i customer_id=c1

# Without a terminal the ask defers. The run pauses in runs.db; resume it later:
agenz resume <run_id> --agent examples/support/support.agenz.yaml \
    --mocks examples/support/mocks.yaml --answer 'decide.on.ask={"Escalate": {"to": "billing"}}'
```

Remove `--mocks` (or a step from `mocks.yaml`) to call the real models through OpenRouter.
