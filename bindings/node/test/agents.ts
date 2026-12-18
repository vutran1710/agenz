// Agent files used by the host-callback tests.

export const TOOLS = `
agenz: 1
name: invoices
types:
  Invoice: { amount: number, status: string }
inputs: { invoice_id: string }
outputs: { invoice: Invoice, receipt: string }
state: { invoice: Invoice, receipt: string }
requires:
  tools:
    lookup_invoice:
      input: { invoice_id: string }
      output: Invoice
    make_receipt:
      input: { amount: number }
      output: string
entry: fetch
steps:
  fetch:
    type: tool
    tool: lookup_invoice
    input: { invoice_id: $input.invoice_id }
    output: $invoice
    next: receipt
  receipt:
    type: tool
    tool: make_receipt
    input: { amount: $invoice.amount }
    output: $receipt
`;

export const HANDLERS = `
agenz: 1
name: customers
types:
  Customer: { id: string, tier: string }
inputs: { customer_id: string }
outputs: { customer: Customer, flags: list<string>, loads: int }
state:
  customer: Customer
  flags: set<string>
  loads: sum<int>
entry: load
steps:
  load:
    type: custom
    handler: load_customer
    next: annotate
  annotate:
    type: custom
    handler: flag_customer
`;

/** A plain `ask(...)`: it asks the run's caller. */
export const REFUND = `
agenz: 1
name: refund-review
types:
  RefundChoice: "Approve | Partial { amount: number } | Reject { reason: string }"
inputs: { order_id: string, amount: number }
outputs: { status: string, refunded: number }
state:
  decision: RefundChoice
entry: review
steps:
  review:
    type: match
    on: ask("Refund {{ $input.amount }} for order {{ $input.order_id }}?", RefundChoice)
    output: $decision
    cases:
      Approve: approved
      Partial: partial
      Reject: declined
  approved:
    type: end
    output: { status: approved, refunded: $input.amount }
  partial:
    type: end
    output: { status: partial, refunded: $decision.amount }
  declined:
    type: end
    output:
      status: '"declined: " + $decision.reason'
      refunded: 0
`;

export const PARALLEL = `
agenz: 1
name: enrich
types:
  Customer: { id: string, tier: string }
inputs: { ticket_id: string }
outputs: { customer: Customer, sources: list<string>, label: string }
state:
  customer: Customer
  sources: set<string>
  label: string
humans:
  triage:
requires:
  tools:
    lookup_customer:
      input: { ticket_id: string }
      output: Customer
    echo:
      input: { text: string }
      output: string
entry: enrich
steps:
  enrich:
    type: parallel
    branches: [customer_lookup, history, labeling]
    join: all
  customer_lookup:
    type: tool
    tool: lookup_customer
    input: { ticket_id: $input.ticket_id }
    output: $customer
    next: note_crm
  note_crm:
    type: custom
    handler: note_source
  history:
    type: custom
    handler: note_source
  labeling:
    type: tool
    tool: echo
    input: { text: 'ask:triage("Label for {{ $input.ticket_id }}?", ["bug", "question"])' }
    output: $label
`;

export const SLOW = `
agenz: 1
name: slow
outputs: { out: string }
state: { out: string }
requires:
  tools:
    slow: { input: {}, output: string }
    fallback: { input: {}, output: string }
entry: wait
steps:
  wait:
    type: tool
    tool: slow
    input: {}
    output: $out
    timeout: 200ms
    on_timeout: use_fallback
  use_fallback:
    type: tool
    tool: fallback
    input: {}
    output: $out
`;

export const SLOW_NO_TIMEOUT = `
agenz: 1
name: slow-run
outputs: { out: string }
state: { out: string }
requires:
  tools:
    slow: { input: {}, output: string }
entry: wait
steps:
  wait:
    type: tool
    tool: slow
    input: {}
    output: $out
`;

export const CUSTOM_LLM = `
agenz: 1
name: proxy
gateways:
  internal:
    adapter: custom
    handler: company_llm_proxy
models:
  main:
    gateway: internal
    model: house-model
    retry: { attempts: 1, backoff: fixed }
inputs: { q: string }
steps:
  answer:
    type: llm
    model: main
    prompt: "Answer: {{ $input.q }}"
`;

export const ENV = `
agenz: 1
name: env-echo
outputs: { greeting: string }
steps:
  done:
    type: end
    output: { greeting: $env.GREETING }
`;

export const BAD = `
agenz: 1
name: bad
entry: nowhere
steps:
  a:
    type: end
`;

/** Pauses on an ask; once answered, runs the slow tool with the answer. */
export const SLOW_AFTER_ASK = `
agenz: 1
name: slow-after-ask
outputs: { out: string }
state: { out: string }
requires:
  tools:
    slow: { input: { go: string }, output: string }
entry: wait
steps:
  wait:
    type: tool
    tool: slow
    input: { go: 'ask("Start?", ["yes", "no"])' }
    output: $out
`;

/**
 * One ask: `call` is `ask` (the caller) or `ask:<name>`. `moderator` is declared without
 * a channel, so only a registered handler or `resume` answers them.
 */
const publish = (call: string) => `
agenz: 1
name: publish
inputs: { title: string }
outputs: { verdict: string }
humans:
  moderator:
steps:
  review:
    type: end
    output:
      verdict: '${call}("Publish {{ $input.title }}?", ["publish", "reject"])'
`;

export const ASK_CALLER = publish("ask");
export const ASK_MODERATOR = publish("ask:moderator");

/**
 * An ask to `admin`, reached over HTTP: `ASK_URL` and `OPS_TOKEN` come from the `env`
 * option. One retry, after the fixed 500 ms pause.
 */
export const ASK_HTTP = `
agenz: 1
name: refund-admin
inputs: { amount: number }
outputs: { verdict: string }
humans:
  admin:
    http:
      url: $env.ASK_URL
      headers: { Authorization: "Bearer {{ $env.OPS_TOKEN }}" }
      timeout: 5s
      retry: { attempts: 1, backoff: fixed }
steps:
  review:
    type: end
    output:
      verdict: 'ask:admin("Refund {{ $input.amount }}?", ["Approve", "Reject"])'
`;

/**
 * `admin`'s `http` config has `signing_key`, which the built-in `http` channel does not
 * take: only a JavaScript `http` plugin accepts it.
 */
export const ASK_HTTP_SIGNED = `
agenz: 1
name: refund-signed
inputs: { amount: number }
outputs: { verdict: string }
humans:
  admin:
    http: { url: "https://x.example/asks", signing_key: "k" }
steps:
  review:
    type: end
    output:
      verdict: 'ask:admin("Refund {{ $input.amount }}?", ["Approve", "Reject"])'
`;

/**
 * `oncall` is reached through a `slack` channel, which only a channel plugin serves; its
 * `token` comes from the `env` option (`SLACK_TOKEN`). `lead` (no channel, never asked)
 * is declared after them, out of name order.
 */
export const ASK_SLACK = `
agenz: 1
name: incident
inputs: { service: string }
outputs: { action: string }
humans:
  oncall:
    slack: { channel: "#ops", token: $env.SLACK_TOKEN }
  lead:
steps:
  page:
    type: end
    output:
      action: 'ask:oncall("{{ $input.service }} is down. Roll back?", ["rollback", "wait"])'
`;
