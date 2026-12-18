import type { RunEvent } from "agenz";
import type { UIMessage } from "ai";

/**
 * A chat message: text, plus the Agenz run events the server streamed with it. `as` is
 * who wrote a user message: the customer, or a person the agent asked (`bill_leader`).
 */
export type ChatMessage = UIMessage<{ as?: string }, { agenz: RunEvent }>;
