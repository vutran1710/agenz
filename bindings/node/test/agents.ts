// Agent files used by the host-callback tests. A run takes text (`$input`) and the
// app's facts (`$context`); its output is the result of the last step that ran.

/** Two app tools; `lookup_invoice`'s input is checked against `InvoiceLookup`. */
export const TOOLS = `
name: invoices
types:
  InvoiceLookup: { invoice_id: text }
tools:
  lookup_invoice:
    input: InvoiceLookup
  make_receipt: {}
steps:
  invoice:
    tool: lookup_invoice
    with: { invoice_id: $input }
  receipt:
    tool: make_receipt
    with: { amount: $invoice.amount }
  done:
    return: { invoice: $invoice, receipt: $receipt }
`;

/** Two `run:` handlers; the second reads what the first returned. */
export const HANDLERS = `
name: customers
steps:
  customer:
    run: load_customer
    with: { id: $context.customer_id, query: $input }
  flags:
    run: flag_customer
`;

/**
 * An ask to the implicit `user` (no `ask:` block): the app's handler answers, or the
 * run pauses until `resume` answers `review`.
 */
export const REFUND = `
name: refund-review
types:
  Refund:
    one of:
      - approve
      - partial: { amount: number }
      - reject: { reason: text }
steps:
  review:
    ask: user
    question: "Refund {{ $context.amount }} for order {{ $input }}?"
    choices: Refund
    next:
      approve: approved
      partial: partial
      reject: declined
  approved:
    return: { status: approved, refunded: $context.amount }
  partial:
    return: { status: partial, refunded: $review.partial.amount }
  declined:
    return: { status: "declined: {{ $review.reject.reason }}", refunded: 0 }
`;

/** Three parallel branches: a tool then a handler, a handler, and an ask to `triage`. */
export const PARALLEL = `
name: enrich
types:
  Label: one of [bug, question]
tools:
  lookup_customer: {}
ask:
  triage: pause
state:
  sources: list of text
steps:
  ticket:
    run: load_ticket
    with: { id: $input }
    next: [customer, history, label]
  customer:
    tool: lookup_customer
    with: { ticket_id: $run.input }
    next: note_crm
  note_crm:
    run: note_source
    with: { source: crm }
    save: sources
    next: done
  history:
    run: note_source
    with: { source: history }
    save: sources
    next: done
  label:
    ask: triage
    question: "Label for {{ $run.input }}?"
    choices: Label
    next: done
  done:
    return: { customer: $customer, sources: $sources, label: $label }
`;

/** `slow` has 200 ms; past that, the step fails over to `use_fallback`. */
export const SLOW = `
name: slow
tools:
  slow: {}
  fallback: {}
steps:
  wait:
    tool: slow
    timeout: 200ms
    on_error: use_fallback
    next: end
  use_fallback:
    tool: fallback
`;

export const SLOW_NO_TIMEOUT = `
name: slow-run
tools:
  slow: {}
steps:
  wait:
    tool: slow
`;

/** Pauses on an ask to `user` (key `start`); once answered, runs the slow tool. */
export const SLOW_AFTER_ASK = `
name: slow-after-ask
tools:
  slow: {}
steps:
  start:
    ask: user
    question: Start?
    choices: yes/no
  wait:
    tool: slow
    with: { go: $start }
`;

/** A prompt step on a `type: custom` gateway, allowed one retry. */
export const CUSTOM_LLM = `
name: proxy
gateways:
  internal: { type: custom }
models:
  main: { use: house-model, via: internal, retries: 1 }
steps:
  answer:
    prompt: "Answer: {{ $input }}"
`;

/** The model behind the custom gateway may call `lookup_invoice`, an app tool. */
export const CUSTOM_LLM_TOOLS = `
name: proxy-tools
gateways:
  internal: { type: custom }
models:
  main: { use: house-model, via: internal, retries: 0 }
tools:
  lookup_invoice:
    description: Find an invoice by id
steps:
  answer:
    prompt: "Answer: {{ $input }}"
    tools: [lookup_invoice]
`;

export const ENV = `
name: env-echo
steps:
  done:
    return: { greeting: $env.GREETING }
`;

export const BAD = `
name: bad
tools:
  t: {}
steps:
  a:
    tool: t
    next: nowhere
`;

/** A tool that asks `admin` (declared `{}`: the app answers) before every call. */
export const CONFIRM = `
name: refund-desk
types:
  RefundRequest: { order: text, amount: number }
tools:
  issue_refund:
    input: RefundRequest
    confirm: admin
ask:
  admin: {}
steps:
  refund:
    tool: issue_refund
    with: { order: $input, amount: $context.amount }
  done:
    return: { refund: $refund }
`;

const VERDICT = `
types:
  Verdict: one of [publish, reject]
`;

/** One ask to the implicit `user` (no `ask:` block). */
export const ASK_USER = `
name: publish
${VERDICT}
steps:
  review:
    ask: user
    question: "Publish {{ $input }}?"
    choices: Verdict
`;

/** One ask to `moderator` (`pause`); `editor` is declared too, never asked. */
export const ASK_MODERATOR = `
name: publish
${VERDICT}
ask:
  moderator: pause
  editor: pause
steps:
  review:
    ask: moderator
    question: "Publish {{ $input }}?"
    choices: Verdict
`;

/** One ask to `customer`, declared `{}`: the app must answer for them. */
export const ASK_CUSTOMER = `
name: publish
${VERDICT}
ask:
  customer: {}
steps:
  review:
    ask: customer
    question: "Publish {{ $input }}?"
    choices: Verdict
`;

/**
 * An ask to `admin`, reached over HTTP: `ASK_URL` and `OPS_TOKEN` come from the `env`
 * option. One retry, after the fixed pause.
 */
export const ASK_HTTP = `
name: refund-admin
types:
  Verdict: one of [approve, reject]
ask:
  admin:
    http:
      url: $env.ASK_URL
      headers: { Authorization: "Bearer {{ $env.OPS_TOKEN }}" }
      timeout: 5s
      retry: { attempts: 1, backoff: fixed }
steps:
  review:
    ask: admin
    question: "Refund {{ $input }}?"
    choices: Verdict
`;

/**
 * `admin`'s `http` config has `signing_key`, which the built-in `http` channel does not
 * take: only a JavaScript `http` plugin accepts it.
 */
export const ASK_HTTP_SIGNED = `
name: refund-signed
types:
  Verdict: one of [approve, reject]
ask:
  admin:
    http: { url: "https://x.example/asks", signing_key: "k" }
steps:
  review:
    ask: admin
    question: "Refund {{ $input }}?"
    choices: Verdict
`;

/**
 * `oncall` is reached through a `slack` channel, which only a channel plugin serves; their
 * `token` comes from the `env` option (`SLACK_TOKEN`). `lead` (`pause`, never asked) is
 * declared after them, out of name order.
 */
/** \`say:\` to someone on Slack, then to someone who has no channel. */
export const SAY_SLACK = `
name: incident
ask:
  oncall:
    slack: { channel: "#ops", token: $env.SLACK_TOKEN }
  lead: pause
steps:
  tell:
    say: oncall
    message: "{{ $input }} is down."
  note:
    say: lead
    message: "Paged oncall about {{ $input }}."
`;

export const ASK_SLACK = `
name: incident
types:
  Action: one of [rollback, wait]
ask:
  oncall:
    slack: { channel: "#ops", token: $env.SLACK_TOKEN }
  lead: pause
steps:
  page:
    ask: oncall
    question: "{{ $input }} is down. Roll back?"
    choices: Action
`;
