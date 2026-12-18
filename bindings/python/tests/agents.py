"""Agent files used by the tests (YAML sources)."""

TOOLS = """
agenz: 1
name: invoice-notes
types:
  Invoice: { amount: number, status: string }
inputs:
  invoice_id: string
outputs:
  invoice: Invoice
  note: string
state:
  invoice: Invoice
  note: string
requires:
  tools:
    lookup_invoice:
      description: "Fetch an invoice by id"
      input: { invoice_id: string, include_lines: bool }
      output: Invoice
    annotate:
      input: { status: string, amount: number }
      output: string
entry: fetch
steps:
  fetch:
    type: tool
    tool: lookup_invoice
    input:
      invoice_id: $input.invoice_id
      include_lines: false
    output: $invoice
    next: note
  note:
    type: tool
    tool: annotate
    input: { status: $invoice.status, amount: $invoice.amount }
    output: $note
"""

CUSTOM = """
agenz: 1
name: customer-loader
types:
  Customer: { id: string, tier: string }
inputs:
  customer_id: string
outputs:
  customer: Customer
  flags: list<string>
  loads: int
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
"""

REFUND = """
agenz: 1
name: refund-review
types:
  RefundChoice: "Approve | Partial { amount: number } | Reject { reason: string }"
  Refund: { amount: number, refund_id: string }
inputs:
  order_id: string
  amount: number
outputs:
  status: string
  refunded: number
state:
  decision: RefundChoice
  refund: Refund
requires:
  tools:
    issue_refund:
      input: { order_id: string, amount: number }
      output: Refund
      side_effects: true
entry: review
steps:
  review:
    type: match
    on: ask("Refund {{ $input.amount }} for order {{ $input.order_id }}?", RefundChoice)
    output: $decision
    cases:
      Approve: full_refund
      Partial: partial_refund
      Reject: declined
  full_refund:
    type: tool
    tool: issue_refund
    input: { order_id: $input.order_id, amount: $input.amount }
    output: $refund
    next: refunded
  partial_refund:
    type: tool
    tool: issue_refund
    input: { order_id: $input.order_id, amount: $decision.amount }
    output: $refund
    next: refunded
  refunded:
    type: end
    output:
      status: refunded
      refunded: $refund.amount
  declined:
    type: end
    output:
      status: '"declined: " + $decision.reason'
      refunded: 0
"""

PARALLEL = """
agenz: 1
name: fan-out
outputs: { results: list<string> }
state: { results: list<string> }
requires:
  tools:
    echo:
      input: { text: string }
      output: string
entry: fan
steps:
  fan:
    type: parallel
    branches: [a, b]
    output: $results
    next: done
  a:
    type: tool
    tool: echo
    input: { text: from a }
  b:
    type: tool
    tool: echo
    input: { text: from b }
  done:
    type: end
    output:
      results: $results
"""

PARALLEL_ASK = PARALLEL.replace("name: fan-out", "name: fan-out-ask").replace(
    "input: { text: from b }", """input: { text: 'ask("Text for b?", ["x", "y"])' }"""
)

SLOW = """
agenz: 1
name: slow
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
"""

SLOW_TIMEOUT = SLOW.replace("name: slow", "name: slow-timeout").replace(
    "    output: $out", "    output: $out\n    timeout: 300ms"
)

LLM = """
agenz: 1
name: proxied-chat
inputs: { q: string }
gateways:
  internal:
    adapter: custom
    handler: company_llm_proxy
models:
  main: { gateway: internal, model: proxy-1 }
entry: answer
steps:
  answer:
    type: llm
    model: main
    prompt: "{{ $input.q }}"
"""

LLM_TOOLS = """
agenz: 1
name: proxied-tools
inputs: { order_id: string }
outputs: { reply: string }
state: { reply: string }
gateways:
  internal:
    adapter: custom
    handler: company_llm_proxy
models:
  main: { gateway: internal, model: proxy-1 }
requires:
  tools:
    lookup_order:
      input: { order_id: string }
      output: { status: string }
entry: answer
steps:
  answer:
    type: llm
    model: main
    prompt: "Where is order {{ $input.order_id }}?"
    tools: [lookup_order]
    max_tool_rounds: 2
    output: $reply
"""

MULTI = """
agenz: 1
name: needs-everything
types:
  Go: go | stop
outputs: { out: string }
state: { out: string }
gateways:
  internal:
    adapter: custom
    handler: proxy
models:
  main: { gateway: internal, model: m }
humans:
  desk:
requires:
  tools:
    t1: { input: {}, output: string }
entry: a
steps:
  a:
    type: tool
    tool: t1
    input: {}
    output: $out
    next: b
  b:
    type: custom
    handler: h1
    next: c
  c:
    type: match
    on: 'ask:desk("Go?", Go)'
    cases:
      go: d
      stop: d
  d:
    type: llm
    model: main
    prompt: "Hi {{ $out }}"
    output: $out
"""

ECHO_JSON = """
agenz: 1
name: echo-json
inputs: { value: json }
outputs: { value: json }
state: { value: json }
requires:
  tools:
    echo:
      input: { value: json }
      output: json
entry: call
steps:
  call:
    type: tool
    tool: echo
    input: { value: $input.value }
    output: $value
"""


def ask_agent(expr: str) -> str:
    """An agent whose single output is the answer to `expr` (an `ask(...)` call)."""
    return f"""
agenz: 1
name: ask-shape
types:
  Handling: approve | deny
  RefundChoice: "Approve | Partial {{ amount: number }} | Reject {{ reason: string }}"
inputs:
  suggested: list<string>
outputs:
  answer: json
steps:
  finish:
    type: end
    output:
      answer: '{expr}'
"""


def people_agent(expr: str) -> str:
    """An agent that declares `moderator` (no channel) and outputs the answer to `expr`:
    `ask(...)` (the caller) or `ask:moderator(...)`."""
    return f"""
agenz: 1
name: people
types:
  Verdict: Approve | Reject
outputs:
  verdict: Verdict
humans:
  moderator:
steps:
  decide:
    type: end
    output:
      verdict: '{expr}'
"""


def http_agent(url: str) -> str:
    """An agent that asks `admin`, who is reached by POSTing to `url` (with the query
    `?team=ops`; the bearer token comes from `$env.OPS_TOKEN`; one retry, 500 ms apart).
    The options are named like Python `requests` arguments, plus `retry`."""
    return (
        """
agenz: 1
name: http-people
types:
  Verdict: Approve | Reject
outputs:
  verdict: Verdict
humans:
  admin:
    http:
      url: "URL"
      params: { team: ops }
      headers: { Authorization: "Bearer {{ $env.OPS_TOKEN }}" }
      timeout: 5s
      retry: { attempts: 1, backoff: fixed }
steps:
  decide:
    type: end
    output:
      verdict: 'ask:admin("Refund?", Verdict)'
"""
    ).replace("URL", url)


ONCALL = """
agenz: 1
name: oncall
types:
  Verdict: Approve | Reject
outputs:
  verdict: Verdict
humans:
  oncall: { slack: { channel: "#ops" } }
steps:
  decide:
    type: end
    output:
      verdict: 'ask:oncall("Page the team?", Verdict)'
"""

ONCALL_SLACK = """
agenz: 1
name: oncall-slack
types:
  Verdict: Approve | Reject
outputs:
  verdict: Verdict
humans:
  oncall: { slack: { channel: "#ops", token: $env.SLACK_TOKEN } }
steps:
  decide:
    type: end
    output:
      verdict: 'ask:oncall("Page the team?", Verdict)'
"""

# `signing_key` is not an option of the built-in `http` channel.
HTTP_SIGNED = """
agenz: 1
name: http-signed
types:
  Verdict: Approve | Reject
outputs:
  verdict: Verdict
humans:
  admin: { http: { url: "https://x.example/asks", signing_key: "k" } }
steps:
  decide:
    type: end
    output:
      verdict: 'ask:admin("Refund?", Verdict)'
"""
