# Agenz chat demo

A chat on one agent file, [`refund-desk.agent.yaml`](refund-desk.agent.yaml), with its
run drawn live beside it. Built with Next.js, the AI SDK's `useChat`, daisyUI, and
`agenz` from npm.

The agent has five steps, run as a pipeline: each step receives what the step before it
passed on. One is ready-made (`type:`): its prompt is fixed inside Agenz, and
`agenz explain refund-desk.agent.yaml topic` prints it. Nothing is a step only to talk:
the customer is told every outcome by a `say:` hook, on the step that did the work or on
the edge that ends the run.

| Step | Does |
| --- | --- |
| `topic` | `type: classify`: the model sorts the message into charged twice, never arrived, damaged, off topic, or unclear; an attempt to change the agent's rules is off topic, as the message is only data to it. Below `min_confidence: 0.6` the result is unclear, the last case, which goes to `clarify`. Off topic ends the run and tells the customer what the desk handles |
| `clarify` | A prompt with the `ask.customer` tool: the model asks the customer what went wrong, offering the three problems as buttons or their own words, and sums up the answer for `topic` to sort again. The loop runs 4 turns at most (`match: $run.runs.clarify < 4`); then the run ends, telling the customer it still can't tell what went wrong |
| `order` | `lookup_order`, a tool provided in code by `app/desk.ts` |
| `approval` | Asks the **bill_leader** to approve or reject the refund, with a reason. A rejection ends the run and tells the customer why |
| `refund` | `issue_refund`, a tool the agent file runs itself (an inline `node -e` command); its `say:` hook tells the customer the amount and reference |

`tests/` holds mocked runs of the agent (`agenz test tests`): off topic, an injection, a
refund the bill leader approves or rejects, and an unclear message clarified by a tap, by
the customer's own words, or not in four turns.

Each question pauses the run: the customer answers in the chat, the bill leader in
their own tab. What the desk tells the customer is its reply in the chat. The right
column draws the agent's graph from `agent.graph()`, laid out by Mermaid left to right,
a dot per step: a step done is white, the step running is blue and pulses, and the
edges the run took turn white with their cases. Below it are the file itself (folding, with the same step
lit) and the run's raw events.

You can edit the file in the page. Saving (⌘S or Save) checks it with the server: errors
are underlined where they are, and a file that loads becomes the one the chat runs, with
its graph redrawn. Your version stays in your browser; Reset goes back to the shipped
file. The file is locked while a run is going, and the chat waits while it has unsaved
changes, so the file you see is always the one that runs. The parts that run programs or
reach outside the agent stay as shipped: `tools:`, `ask:`, `gateways:` and `checkpoints:`
must match the shipped file, `prompts:` holds texts rather than a folder, and no edited
part may set `command`, `http`, `mcp`, `url`, `via` and the like. A file the server can't
read for that check is refused.

```sh
npm install
npm run build && npm start      # http://localhost:3000
```

Paste an OpenRouter key at the top. The page checks it with OpenRouter, and the chat
opens once it is valid. `topic` calls the model through OpenRouter with that
key (`model:` in the agent file). The key stays in your browser and is sent with each
request.

| File | What it does |
| --- | --- |
| `refund-desk.agent.yaml` | The agent: steps, tools, people, model |
| `app/desk.ts` | Loads the agent from the file as saved in the page, provides `lookup_order`, draws its graph with Mermaid |
| `app/api/chat/route.ts` | Runs the saved file and streams each run's events to the chat |
| `app/api/check/route.ts` | Checks a file when you save it, and returns its graph |
| `app/demo.tsx` | The chat: messages, questions and their answers |
| `app/trace.tsx` | The graph and the file (CodeMirror, editable), lit from the run's events |
