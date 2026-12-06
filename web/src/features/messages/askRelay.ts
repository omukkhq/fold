import { apiErrorCode } from "@/api/errors";
import type { MessageAsk } from "@/api/messages";
import { failureText } from "@/format/failure";
import { bareName } from "@/people/names";

/** What the main agent relayed for an ask: the label over the user's quoted words, which are plain text. */
export interface RelayedNote {
  label: string;
  words: string | null;
}

/** The label and the user's words of an ask that main answered or closed for the user; null while the ask waits and for an answer that a human or the asking agent gave. */
export function relayedNote(ask: MessageAsk | null): RelayedNote | null {
  if (ask === null || ask.state === "open" || ask.relayed_by === null) {
    return null;
  }
  const by = bareName(ask.relayed_by);
  const words = ask.user_words?.trim() ?? "";
  return {
    label:
      ask.state === "closed"
        ? `Closure relayed by ${by}`
        : `Answer relayed by ${by}`,
    words: words === "" ? null : words,
  };
}

/** The daemon says who may reopen; the web offers the button only when it says yes. */
export function canReopen(ask: MessageAsk | null): boolean {
  return ask?.can_reopen === true;
}

const REOPEN_TEXTS: Readonly<Record<string, string>> = {
  ask_still_open: "This ask waits for an answer already.",
};

/** The sentence for a refused reopen, by the error's code. */
export function reopenFailureText(error: unknown): string {
  const code = apiErrorCode(error);
  return (code === null ? undefined : REOPEN_TEXTS[code]) ?? failureText(error);
}
