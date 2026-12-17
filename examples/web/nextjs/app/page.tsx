"use client";

import { useState, type FormEvent } from "react";

interface Pending {
  key: string;
  question: string;
}

interface RunResult {
  runId: string;
  status: string;
  pending: Pending[];
  output?: { reply: string; refunded: boolean };
  error?: { kind: string; message: string };
}

interface Reply {
  nextPid: number;
  workerPid?: number;
  result?: RunResult;
  error?: { code: string; message: string };
}

async function post(url: string, body: unknown): Promise<Reply> {
  const res = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  return res.json();
}

export default function Home() {
  const [orderId, setOrderId] = useState("A-1");
  const [message, setMessage] = useState("I was charged twice");
  const [reason, setReason] = useState("already shipped");
  const [reply, setReply] = useState<Reply | null>(null);
  const [busy, setBusy] = useState(false);

  async function act(url: string, body: unknown) {
    setBusy(true);
    try {
      setReply(await post(url, body));
    } finally {
      setBusy(false);
    }
  }

  function start(e: FormEvent) {
    e.preventDefault();
    void act("/api/runs", { order_id: orderId, message });
  }

  const run = reply?.result;
  const ask = run?.status === "paused" ? run.pending[0] : undefined;
  const answer = (value: unknown) => {
    if (run && ask) void act(`/api/runs/${run.runId}/resume`, { answers: { [ask.key]: value } });
  };

  return (
    <main>
      <h1>Refund desk</h1>
      <form onSubmit={start}>
        <p>
          <label>
            Order <input value={orderId} onChange={(e) => setOrderId(e.target.value)} size={6} />
          </label>{" "}
          (A-1, A-2 or A-3)
        </p>
        <p>
          <label>
            Message <input value={message} onChange={(e) => setMessage(e.target.value)} size={40} />
          </label>
        </p>
        <button disabled={busy}>Start a run</button>
      </form>

      {reply && (
        <section>
          <p>
            Next pid {reply.nextPid}
            {reply.workerPid !== undefined && <>, worker pid {reply.workerPid}</>}
          </p>
          {reply.error && (
            <p>
              Error {reply.error.code}: {reply.error.message}
            </p>
          )}
          {run && (
            <p>
              Run <code>{run.runId}</code> is <b>{run.status}</b>
            </p>
          )}
          {ask && (
            <div>
              <p>{ask.question}</p>
              <button disabled={busy} onClick={() => answer("Approve")}>
                Approve
              </button>{" "}
              <button disabled={busy} onClick={() => answer({ Reject: { reason } })}>
                Reject
              </button>{" "}
              <input value={reason} onChange={(e) => setReason(e.target.value)} aria-label="Reason" />
            </div>
          )}
          {run?.output && (
            <p>
              {run.output.reply} <i>({run.output.refunded ? "refunded" : "not refunded"})</i>
            </p>
          )}
          {run?.error && <p>Failed: {run.error.message}</p>}
        </section>
      )}
    </main>
  );
}
