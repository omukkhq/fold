import type { MessageView, RecipientView, ThreadView } from "@/api/messages";

export function recipient(
  name: string,
  fields: Partial<RecipientView> = {},
): RecipientView {
  return {
    name,
    addressed_as: "agent",
    delivered_at: null,
    acknowledged_at: null,
    pushed_at: null,
    reachable: null,
    forwarded_to: null,
    ...fields,
  };
}

export function message(
  id: string,
  fields: Partial<MessageView> = {},
): MessageView {
  return {
    id,
    thread: id,
    sender: "frontend/ui",
    recipients: [],
    body: "",
    sent_at: 0,
    reply_to: null,
    task: null,
    proposal: null,
    request: null,
    choices: [],
    header: null,
    asks_human: false,
    lines: null,
    questions: [],
    answers: [],
    answers_ask: null,
    ask: null,
    worker_question: false,
    ...fields,
  };
}

export function thread(
  id: string,
  fields: Partial<ThreadView> = {},
): ThreadView {
  return {
    id,
    task: null,
    proposal: null,
    request: null,
    participants: ["human:tanim", "frontend"],
    awaiting_human: false,
    closable: false,
    last_at: 0,
    messages: [],
    ...fields,
  };
}
