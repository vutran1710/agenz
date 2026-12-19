# Agenz chat demo

A chat on one agent file, [`refund-desk.agent.yaml`](refund-desk.agent.yaml), with its
run drawn live beside it. Built with Next.js, the AI SDK's `useChat`, daisyUI, and
`agenz` from npm.

The agent has nine steps, run as a pipeline: each step receives what the step before it
passed on. Two are ready-made (`type:`): their prompts are fixed inside Agenz, and
`agenz explain refund-desk.agent.yaml topic` prints them.

| Step | Does |
| --- | --- |
| `screen` | `type: guard`: checks the free-text message is safe to act on; an attempt to change the agent's rules goes to `refuse` |
| `topic` | `type: classify`: the model sorts the message into charged twice, never arrived, damaged, off topic, or unclear. It never asks: when unsure, the result is unclear, the last case, which goes to `clarify` |
| `clarify` | Asks the **customer** what went wrong: a button per problem, or their own words. The answer goes back to `topic`, which sorts it. It runs once (`max_runs: 1`): still unclear goes to `refuse` |
| `order` | `lookup_order`, a tool provided in code by `app/desk.ts` |
| `approval` | Asks the **bill_leader** to approve or reject the refund, with a reason |
| `refund` | `issue_refund`, a tool the agent file runs itself (an inline `node -e` command) |
| `paid`, `declined` | `say: customer`: tells the customer the refund went out, or why it didn't |
| `refuse` | `say: customer`: a clear refusal, the desk only handles refunds |

`tests/` holds mocked runs of the agent (`agenz test tests`): off topic, an injection, a
refund the bill leader approves or rejects, and an unclear message clarified by a tap, by
the customer's own words, or not at all.

Each question pauses the run: the customer answers in the chat, the bill leader in
their own tab. The right column draws the agent's graph from the file, left to right:
a step done is white, the step running is blue and pulses, and the edges the run took
turn white with their cases. Below it are the file itself (folding, with the same step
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
opens once it is valid. `screen` and `topic` call the model through OpenRouter with that
key (`model:` in the agent file). The key stays in your browser and is sent with each
request.

| File | What it does |
| --- | --- |
| `refund-desk.agent.yaml` | The agent: steps, tools, people, model |
| `app/desk.ts` | Loads the agent from the file as saved in the page, provides `lookup_order` |
| `app/api/chat/route.ts` | Runs the saved file and streams each run's events to the chat |
| `app/api/check/route.ts` | Checks a file when you save it |
| `app/demo.tsx` | The chat: messages, questions and their answers |
| `app/graph.ts` | The agent file read as steps and edges, laid out left to right |
| `app/trace.tsx` | The graph (SVG) and the file (CodeMirror, editable), lit from the run's events |
