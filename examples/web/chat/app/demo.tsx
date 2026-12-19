"use client";

import { useChat } from "@ai-sdk/react";
import { DefaultChatTransport } from "ai";
import type { AskRequest, Diagnostic, RunEvent, RunResult } from "agenz";
import { useEffect, useRef, useState } from "react";

import { Trace, type Editing, type Inbox } from "./trace";
import type { ChatMessage } from "./types";

const ORDERS = ["A-1", "A-2", "A-3"];
const TRY = ["I was charged twice for this order", "What's the weather in Paris?"];
const label = (s: string) => s.replace(/_/g, " ");
const eventsOf = (m: ChatMessage) => m.parts.flatMap((p) => (p.type === "data-agenz" ? [p.data] : []));
const endOf = (events: RunEvent[]) => events.findLast((e) => e.type === "run_ended")?.result as RunResult | undefined;

type Answer = (ask: AskRequest, value: unknown, text: string) => void;

/** A question with a button per choice; a choice with a field (reject: { reason }) takes the text typed. */
function Choices({ ask, onAnswer }: { ask: AskRequest; onAnswer?: Answer }) {
  const [text, setText] = useState("");
  const field = (form: unknown) => Object.keys((form as { properties?: object })?.properties ?? {})[0];
  const withField = ask.choices.find((c) => c.form);
  if (!onAnswer) return null;
  return (
    <div className="mt-3 flex flex-wrap gap-2">
      {ask.choices.map((c) => {
        const f = c.form && field(c.form);
        const name = String(c.value);
        return (
          <button
            key={name}
            className={`btn btn-sm ${f ? "btn-neutral" : "btn-primary"}`}
            disabled={!!f && !text.trim()}
            onClick={() => onAnswer(ask, f ? { [name]: { [f]: text.trim() } } : c.value, f ? `${label(name)}: ${text.trim()}` : label(name))}
          >
            {label(c.label)}
          </button>
        );
      })}
      {withField && (
        <input className="input input-sm min-w-40 flex-1" placeholder={`${field(withField.form)} to ${withField.label}`} value={text} onChange={(e) => setText(e.target.value)} />
      )}
    </div>
  );
}

/** The agent's side of the chat: what it told the customer, working, a question, or a failure. */
function Reply({ events, onAnswer }: { events: RunEvent[]; onAnswer?: Answer }) {
  const r = endOf(events);
  const step = events.findLast((e) => e.type === "step_started")?.step;
  // The desk's replies are what its `say:` hooks told the customer.
  const told = events.flatMap((e) => (e.type === "said" && e.to === "customer" ? [e.message] : []));
  const ask = r?.status === "paused" ? r.pending[0] : undefined;
  const inChat = ask?.to === "customer"; // anyone else answers in their own tab, beside the trace
  return (
    <div className="chat chat-start">
      <div className="chat-header">{inChat ? `refund-desk asks the ${label(ask.to)}` : "refund-desk"}</div>
      <div className={`chat-bubble ${r?.status === "failed" ? "chat-bubble-error" : ""}`}>
        {told.map((m, i) => <p key={i}>{m}</p>)}
        {!r && <><span className="loading loading-dots loading-xs align-middle" /> {step}</>}
        {ask && !inChat && <>Waiting for the {label(ask.to)} to decide.</>}
        {inChat && <>{ask.question}<Choices ask={ask} onAnswer={onAnswer} /></>}
        {inChat && ask.allowOther && onAnswer && <p className="mt-2 text-xs opacity-60">Or answer below, in your own words.</p>}
        {r?.status === "failed" && r.error?.message}
      </div>
    </div>
  );
}

/** The OpenRouter key, checked with OpenRouter as it is typed; the chat opens once it is valid. */
function useKey() {
  const [key, setKey] = useState("");
  const [state, setState] = useState<"empty" | "checking" | "valid" | "invalid">("empty");
  const [reason, setReason] = useState("");
  useEffect(() => {
    setKey(localStorage.getItem("openrouter-key") ?? "");
  }, []);
  useEffect(() => {
    localStorage.setItem("openrouter-key", key);
    setReason("");
    if (!key) return void setState("empty");
    setState("checking");
    const abort = new AbortController();
    const t = setTimeout(() => {
      // Say why a key is refused: OpenRouter's own message, or why it could not be reached.
      fetch("https://openrouter.ai/api/v1/key", { headers: { Authorization: `Bearer ${key}` }, signal: abort.signal })
        .then(async (r) => {
          if (!r.ok) setReason(`OpenRouter answered ${r.status}: ${(await r.json().catch(() => null))?.error?.message ?? r.statusText}`);
          setState(r.ok ? "valid" : "invalid");
        })
        .catch((e) => {
          if (e.name === "AbortError") return;
          setReason(`Could not reach OpenRouter to check the key: ${e.message}`);
          setState("invalid");
        });
    }, 400);
    return () => {
      clearTimeout(t);
      abort.abort();
    };
  }, [key]);
  return { key, setKey, state, reason };
}

/**
 * The agent file the chat runs, and your edits to it. Saving checks the edit with the
 * server; a file that loads becomes the one the chat runs, kept in this browser.
 */
/** The server's check of an agent file: what is wrong with it, and its graph (an SVG) when it loads. */
async function checked(yaml: string) {
  const res = await fetch("/api/check", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ yaml }) });
  return (await res.json()) as { diagnostics: Diagnostic[]; graph?: string };
}

function useAgentFile(shipped: string, shippedGraph: string, running: boolean): Editing & { saved: string; graph: string } {
  const [saved, setSaved] = useState(shipped);
  const [draft, setDraft] = useState(shipped);
  const [graph, setGraph] = useState(shippedGraph);
  const [diagnostics, setDiagnostics] = useState<Diagnostic[]>([]);
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    const mine = localStorage.getItem("agent-file");
    if (!mine) return;
    [setSaved, setDraft].forEach((set) => set(mine));
    void checked(mine).then(({ graph }) => graph && setGraph(graph));
  }, []);

  const unsaved = draft !== saved || diagnostics.some((d) => d.level === "error");
  const save = async () => {
    if (running || saving) return;
    setSaving(true);
    try {
      const { diagnostics: found, graph } = await checked(draft);
      setDiagnostics(found);
      if (found.some((d) => d.level === "error") || !graph) return;
      setSaved(draft);
      setGraph(graph);
      draft === shipped ? localStorage.removeItem("agent-file") : localStorage.setItem("agent-file", draft);
    } finally {
      setSaving(false);
    }
  };
  const reset = () => {
    [setSaved, setDraft].forEach((set) => set(shipped));
    setGraph(shippedGraph);
    setDiagnostics([]);
    localStorage.removeItem("agent-file");
  };

  // ⌘S / Ctrl+S saves, in the editor or anywhere on the page.
  const onKey = useRef<(e: KeyboardEvent) => void>(null);
  onKey.current = (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "s") (e.preventDefault(), void save());
  };
  useEffect(() => {
    const h = (e: KeyboardEvent) => onKey.current?.(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  return { saved, graph, draft, setDraft, open: !running, unsaved, changed: saved !== shipped, saving, diagnostics, save: () => void save(), reset };
}

export function Demo({ shipped, shippedGraph }: { shipped: string; shippedGraph: string }) {
  const { key, setKey, state: keyState, reason: keyReason } = useKey();
  const [orderId, setOrderId] = useState(ORDERS[0]);
  const [input, setInput] = useState("");
  const { messages, sendMessage, status, error } = useChat<ChatMessage>({ transport: new DefaultChatTransport({ api: "/api/chat" }) });

  const busy = status === "submitted" || status === "streaming";
  const ready = keyState === "valid" && !busy;
  // The chat runs the file as saved: answers resume a run on the file it started with.
  const send = (text: string, as = "customer", answer?: object) => sendMessage({ text, metadata: { as } }, { body: { key, orderId, answer, yaml: file.saved } });
  const answer: Answer = (ask, value, text) => void send(text, ask.to, { runId: ask.runId, key: ask.key, value });

  // The run the chat is on: the trace follows it across the messages that started and resumed it.
  const all = messages.flatMap(eventsOf);
  const runId = all.findLast((e) => e.type === "run_started")?.runId;
  const run = all.filter((e) => e.runId === runId);
  const waiting = endOf(run)?.status === "paused" ? endOf(run)!.pending[0] : undefined;
  // A run going (streaming, or paused on a question) locks the file it runs.
  const file = useAgentFile(shipped, shippedGraph, busy || !!waiting);
  // A new message needs the file you see to be the file that runs.
  const canStart = ready && !file.unsaved;

  // The bill leader answers in their own tab beside the trace, not in the customer's chat.
  const decide = waiting && waiting.to !== "customer" ? waiting : undefined;
  const inbox: Inbox = {
    name: "bill_leader",
    waiting: decide?.askId,
    body: decide ? (
      <div className="p-2">
        <p className="text-sm font-semibold text-primary">refund-desk asks</p>
        <p className="mt-1 text-lg leading-snug">{decide.question}</p>
        <Choices ask={decide} onAnswer={ready ? answer : undefined} />
      </div>
    ) : (
      <p className="p-2 opacity-60">No question for the bill leader right now.</p>
    ),
  };

  const end = useRef<HTMLDivElement>(null);
  useEffect(() => {
    end.current?.scrollIntoView({ block: "end", behavior: "smooth" });
  }, [messages]);

  const submit = (text: string) => {
    if (!text.trim() || !ready || (!waiting && !canStart)) return;
    // While the customer is asked something, the chat box answers it in free text.
    if (waiting?.to === "customer") answer(waiting, { other: text.trim() }, text.trim());
    else void send(text.trim());
    setInput("");
  };

  return (
    <main className="grid h-screen grid-cols-[minmax(360px,5fr)_6fr] max-lg:h-auto max-lg:grid-cols-1">
      <section className="flex min-h-0 flex-col gap-4 p-6">
        <header className="flex flex-wrap items-center justify-between gap-3">
          <h1 className="text-2xl font-extrabold">Refund desk</h1>
          <label className="input input-sm w-72 bg-base-200">
            <input type="password" placeholder="OpenRouter key" value={key} onChange={(e) => setKey(e.target.value.trim())} />
            <span className={`badge badge-sm ${keyState === "valid" ? "badge-neutral" : keyState === "invalid" ? "badge-primary" : "badge-ghost"}`}>
              {{ empty: "needed", checking: "checking", valid: "valid", invalid: "rejected" }[keyState]}
            </span>
          </label>
        </header>
        {keyReason && <p className="-mt-2 text-right text-sm text-primary">{keyReason}</p>}

        <div className="min-h-0 flex-1 overflow-y-auto">
          {messages.length === 0 && (
            <div className="flex h-full flex-col items-start justify-end gap-2 pb-2">
              <p className="opacity-70">Write as the customer of the order picked below. Try:</p>
              {TRY.map((t) => (
                <button key={t} className="btn btn-sm btn-ghost bg-base-200" disabled={!canStart} onClick={() => setInput(t)}>{t}</button>
              ))}
            </div>
          )}
          {messages.map((m, i) =>
            m.role === "user" ? (
              <div key={m.id} className="chat chat-end">
                <div className="chat-header">{label(m.metadata?.as ?? "customer")}</div>
                <div className={`chat-bubble ${m.metadata?.as === "bill_leader" ? "chat-bubble-primary" : "chat-bubble-neutral"}`}>
                  {m.parts.map((p) => (p.type === "text" ? p.text : "")).join("")}
                </div>
              </div>
            ) : (
              <Reply key={m.id} events={eventsOf(m)} onAnswer={i === messages.length - 1 && ready ? answer : undefined} />
            ),
          )}
          {error && <div className="alert alert-error mt-2">{error.message}</div>}
          <div ref={end} />
        </div>

        <form className="join w-full" onSubmit={(e) => (e.preventDefault(), submit(input))}>
          <select className="select join-item w-24 bg-base-200" value={orderId} onChange={(e) => setOrderId(e.target.value)} disabled={!ready || !!waiting} aria-label="Order">
            {ORDERS.map((o) => <option key={o}>{o}</option>)}
          </select>
          <input
            className="input join-item flex-1 bg-base-200"
            disabled={!ready || waiting?.to === "bill_leader" || (!waiting && !canStart)}
            placeholder={
              keyState !== "valid" ? "Add a valid OpenRouter key to start"
              : !waiting && file.unsaved ? "Save the agent file to chat with it"
              : waiting?.to === "bill_leader" ? "Waiting for the bill leader"
              : waiting ? "Answer the question above"
              : "Write as the customer"
            }
            value={input}
            onChange={(e) => setInput(e.target.value)}
          />
          <button className="btn btn-primary join-item" disabled={!ready || !input.trim() || waiting?.to === "bill_leader" || (!waiting && !canStart)}>Send</button>
        </form>
      </section>

      <Trace edit={file} graph={file.graph} events={run} inbox={inbox} />
    </main>
  );
}
