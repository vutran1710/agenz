"""Agent files used by the tests (YAML sources)."""

# Two tools with `input:` types (so their functions' signatures are checked against
# them), called one after the other; the run ends with a record of both results.
TOOLS = """
name: invoice-notes
types:
  InvoiceLookup: { invoice_id: text, include_lines: yes/no }
  Note: { status: text, amount: number }
tools:
  lookup_invoice:
    input: InvoiceLookup
  annotate:
    input: Note
steps:
  invoice:
    tool: lookup_invoice
    with: { invoice_id: $input, include_lines: false }
  note:
    tool: annotate
    with: { status: $invoice.status, amount: $invoice.amount }
  done:
    return: { invoice: $invoice, note: $note }
"""

# `run:` handlers: the first reads `$context`, the second the first's result.
HANDLERS = """
name: account-loader
steps:
  account:
    run: load_account
    with: { user_id: $context.user_id }
  tags:
    run: tag_account
    with: { plan: $account.plan }
  done:
    return: { account: $account, tags: $tags }
"""

# One `run:` handler and nothing else: the run's output is its result.
HANDLER = """
name: one-handler
steps:
  only:
    run: compute
    with: { text: $input }
"""

# An `ask:` step put to the implicit `user`, routing on the choice.
REFUND = """
name: refund-review
types:
  Refund:
    one of:
      - approve
      - partial: { amount: number }
      - reject: { reason: text }
  RefundRequest: { order: text, amount: number }
tools:
  issue_refund:
    input: RefundRequest
steps:
  review:
    ask:
      user: "Refund {{ $context.amount }} for order {{ $context.order }}?"
    choices: Refund
    next:
      approve: full_refund
      partial: partial_refund
      reject: declined
  full_refund:
    tool: issue_refund
    with: { order: $context.order, amount: $context.amount }
    save: refund
    next: refunded
  partial_refund:
    tool: issue_refund
    with: { order: $context.order, amount: $review.partial.amount }
    save: refund
    next: refunded
  refunded:
    return: { status: refunded, refunded: $refund.amount }
  declined:
    return: { status: "declined: {{ $review.reject.reason }}", refunded: 0 }
"""

# Two branches run in parallel and meet at `done`.
PARALLEL = """
name: fan-out
tools:
  echo: {}
steps:
  start:
    tool: echo
    with: { text: start }
    next: [a, b]
  a:
    tool: echo
    with: { text: from a }
    next: done
  b:
    tool: echo
    with: { text: from b }
    next: done
  done:
    return: [$a, $b]
"""

# The same, with branch `b` asking the user for its text.
PARALLEL_ASK = PARALLEL.replace("name: fan-out", "name: fan-out-ask").replace(
    "    with: { text: from b }", '    with:\n      text: ask.user("Text for b?", $context.options)'
)

SLOW = """
name: slow
tools:
  slow: {}
steps:
  wait:
    tool: slow
"""

SLOW_TIMEOUT = SLOW.replace("name: slow", "name: slow-timeout") + "    timeout: 300ms\n"

# A prompt step on a `type: custom` gateway, without retries.
LLM = """
name: proxied-chat
gateways:
  internal: { type: custom }
models:
  main: { use: proxy-1, via: internal, retries: 0 }
steps:
  answer:
    prompt: "{{ $input }}"
"""

# A prompt step whose model may call a tool.
LLM_TOOLS = """
name: proxied-tools
types:
  OrderQuery: { order_id: text }
gateways:
  internal: { type: custom }
models:
  main: { use: proxy-1, via: internal, retries: 0 }
tools:
  lookup_order:
    input: OrderQuery
steps:
  answer:
    prompt: "Where is order {{ $input }}?"
    tools: [lookup_order]
    max_tool_rounds: 2
"""

# One callback of each kind, in order: tool `t1` (step a), handler `h1` (b), the person
# `desk` (c), the custom gateway `proxy` (d).
MULTI = """
name: needs-everything
types:
  Go: one of [go, stop]
gateways:
  proxy: { type: custom }
models:
  main: { use: m, via: proxy, retries: 0 }
ask:
  desk: {}
tools:
  t1: {}
steps:
  a:
    tool: t1
  b:
    run: h1
  c:
    ask:
      desk: "Go?"
    choices: Go
  d:
    prompt: "Hi {{ $a }}"
"""

# A tool that takes and returns any JSON value (`$context.value`).
ECHO_JSON = """
name: echo-json
tools:
  echo: {}
steps:
  call:
    tool: echo
    with: { value: $context.value }
"""


def ask_agent(question: str) -> str:
    """An agent whose output is the answer to one `ask:` step to `user`. `question` is
    the step's fields (YAML, two-space indented) whose first line is
    `    question: "<text>"`; that text becomes `ask: { user: "<text>" }`."""
    first, _, rest = question.partition("\n")
    text = first.split("question:", 1)[1].strip()
    question = rest
    return f"""
name: ask-shape
types:
  Handling: one of [approve, deny]
  Refund:
    one of:
      - approve
      - partial: {{ amount: number }}
      - reject: {{ reason: text }}
  Tags: one of [p1, p2, p3]
steps:
  answer:
    ask: {{ user: {text} }}
{question}
"""


# Asks the implicit `user` (no `ask:` block).
ASK_USER = """
name: ask-user
types:
  Verdict: one of [approve, reject]
steps:
  decide:
    ask:
      user: "Publish?"
    choices: Verdict
"""

# Asks `moderator`, declared `pause` (nobody is reached: without a handler the run pauses).
ASK_MODERATOR = """
name: ask-moderator
types:
  Verdict: one of [approve, reject]
ask:
  moderator: pause
steps:
  decide:
    ask:
      moderator: "Publish?"
    choices: Verdict
"""

# Asks `customer`, declared `{}`: the app must answer for them.
ASK_CUSTOMER = """
name: ask-customer
types:
  Verdict: one of [approve, reject]
ask:
  customer: {}
steps:
  decide:
    ask:
      customer: "Publish?"
    choices: Verdict
"""


def http_agent(url: str) -> str:
    """An agent that asks `admin`, who is reached by POSTing to `url` (with the query
    `?team=ops`; the bearer token comes from `$env.OPS_TOKEN`; one retry, fixed backoff).
    The options are named like Python `requests` arguments, plus `retry`."""
    return (
        """
name: http-people
types:
  Verdict: one of [approve, reject]
ask:
  admin:
    http:
      url: "URL"
      params: { team: ops }
      headers: { Authorization: "Bearer {{ $env.OPS_TOKEN }}" }
      timeout: 5s
      retry: { attempts: 1, backoff: fixed }
steps:
  decide:
    ask:
      admin: "Refund?"
    choices: Verdict
"""
    ).replace("URL", url)


def oncall_agent(channel: str) -> str:
    """An agent that asks `oncall`, reached on `channel` (`ask.oncall.<channel>`)."""
    return f"""
name: oncall
types:
  Verdict: one of [approve, reject]
ask:
  oncall: {channel}
steps:
  decide:
    ask:
      oncall: "Page the team?"
    choices: Verdict
"""


# `oncall` on `slack`, a kind only a plugin provides.
ONCALL = oncall_agent('{ slack: { channel: "#ops" } }')
ONCALL_SLACK = oncall_agent('{ slack: { channel: "#ops", token: $env.SLACK_TOKEN } }')
# `signing_key` is not an option of the built-in `http` channel.
HTTP_SIGNED = oncall_agent('{ http: { url: "https://x.example/asks", signing_key: "k" } }').replace(
    "name: oncall", "name: http-signed"
)

# A tool that asks the user to confirm every call (key `refund.confirm`).
CONFIRM = """
name: confirm-refund
types:
  RefundRequest: { order: text, amount: number }
tools:
  issue_refund:
    input: RefundRequest
    confirm: { user: "Refund {{ $amount }} on order {{ $order }}?" }
steps:
  refund:
    tool: issue_refund
    with: { order: $context.order, amount: $context.amount }
  done:
    return: { refund: $refund }
"""

# An inline ask: the user picks the draft the tool is called with (key `send.with.body`).
INLINE_ASK = """
name: inline-ask
tools:
  send: {}
steps:
  send:
    tool: send
    with:
      body: ask.user("Which draft?", $context.drafts)
"""
