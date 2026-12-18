import path from "node:path";

import { agent, type Agent } from "agenz";
import { createUIMessageStream, createUIMessageStreamResponse } from "ai";

import type { ChatMessage } from "../../types";

export const runtime = "nodejs";

const ORDERS: Record<string, { status: string; amount: number }> = {
  "A-1": { status: "paid", amount: 40 },
  "A-2": { status: "shipped", amount: 99 },
  "A-3": { status: "paid", amount: 15.5 },
};

// One agent per OpenRouter key. A run that pauses waits in the agent's memory and is
// resumed by a later request.
const desks = new Map<string, Promise<Agent>>();

function refundDesk(key: string): Promise<Agent> {
  if (!desks.has(key)) {
    const desk = agent(path.join(process.cwd(), "refund-desk.agent.yaml"), {
      env: { OPENROUTER_API_KEY: key }, // the only variable the agent sees
      // The tool the agent file leaves to the app; issue_refund runs from the file itself.
      tools: { lookup_order: ({ order_id }) => ORDERS[order_id] ?? { status: "unknown", amount: 0 } },
    });
    desk.catch(() => desks.delete(key));
    desks.set(key, desk);
  }
  return desks.get(key)!;
}

export async function POST(req: Request) {
  const { messages, key, orderId, answer } = (await req.json()) as {
    messages: ChatMessage[];
    key: string;
    orderId: string;
    answer?: { runId: string; key: string; value: unknown };
  };
  if (!key) return Response.json({ error: "Add your OpenRouter key" }, { status: 400 });
  const desk = await refundDesk(key);

  // A new run on the customer's message, or an answer to the question it paused on.
  const text = messages.at(-1)?.parts.map((p) => (p.type === "text" ? p.text : "")).join("") ?? "";
  const events = answer
    ? desk.streamResume(answer.runId, { [answer.key]: answer.value as never })
    : desk.stream(text, { context: { order_id: orderId } });

  // Every run event goes to the page as a data part: the chat and the trace read them.
  const stream = createUIMessageStream<ChatMessage>({
    async execute({ writer }) {
      writer.write({ type: "start" });
      for await (const event of events) writer.write({ type: "data-agenz", data: event });
    },
    onError: (e) => (e instanceof Error ? e.message : String(e)),
  });
  return createUIMessageStreamResponse({ stream });
}
