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

export const REFUND = `
agenz: 1
name: refund-review
types:
  RefundChoice: "Approve | Partial { amount: number } | Reject { reason: string }"
inputs: { order_id: string, amount: number }
outputs: { status: string, refunded: number }
state:
  decision: RefundChoice
human_hook: review_queue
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
    input: { text: 'ask("Label for {{ $input.ticket_id }}?", ["bug", "question"], via: triage)' }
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
    input: { go: 'ask("Start?", ["yes", "no"], via: gate)' }
    output: $out
`;
