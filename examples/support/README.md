# Example: support agent

`support.agent.yaml` classifies a message and drafts an answer with tool use. It
reviews the draft in a bounded loop, then asks a person whether to send it, reject it
or escalate it.

```bash
agenz validate examples/support/support.agent.yaml      # needs OPENROUTER_API_KEY, or --lenient-env
agenz graph    examples/support/support.agent.yaml      # Mermaid flowchart
agenz test     examples/support/tests                   # mocked models, tools and answers

# Interactive run: models and tools are mocked; the person is asked in the terminal.
agenz run examples/support/support.agent.yaml "I was charged twice" \
    --context customer_id=c1 --mocks examples/support/mocks.yaml

# Without a terminal the ask pauses the run in ./agenz.db; resume it later:
agenz resume <run_id> --agent examples/support/support.agent.yaml \
    --mocks examples/support/mocks.yaml --answer 'decide={"escalate": {"team": "billing"}}'
```

Remove `--mocks` (or a step from `mocks.yaml`) to call the real models through OpenRouter.
