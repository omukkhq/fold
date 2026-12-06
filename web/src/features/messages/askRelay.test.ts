import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { MessageAsk } from "@/api/messages";
import { canReopen, relayedNote, reopenFailureText } from "./askRelay";

const ask = (fields: Partial<MessageAsk> = {}): MessageAsk => ({
  state: "answered",
  can_reopen: false,
  relayed_by: null,
  user_words: null,
  ...fields,
});

describe("relayedNote", () => {
  it("labels the answers main relayed with the user's words", () => {
    expect(
      relayedNote(
        ask({ relayed_by: "main", user_words: "Use SQLite, it is a demo" }),
      ),
    ).toEqual({
      label: "Answer relayed by main",
      words: "Use SQLite, it is a demo",
    });
  });

  it("labels a closure without answers that main relayed", () => {
    expect(
      relayedNote(
        ask({ state: "closed", relayed_by: "main", user_words: "Skip it" }),
      ),
    ).toEqual({ label: "Closure relayed by main", words: "Skip it" });
  });

  it("names a relaying human by the bare name and keeps the words as typed", () => {
    expect(
      relayedNote(
        ask({ relayed_by: "human:tanim", user_words: "  <b>ok</b>\n2 " }),
      ),
    ).toEqual({ label: "Answer relayed by tanim", words: "<b>ok</b>\n2" });
  });

  it("gives no words for blank or missing words", () => {
    expect(
      relayedNote(ask({ relayed_by: "main", user_words: " " }))?.words,
    ).toBeNull();
    expect(relayedNote(ask({ relayed_by: "main" }))?.words).toBeNull();
  });

  it("gives nothing for an open ask, a human's answer or a message that asks nothing", () => {
    expect(relayedNote(ask({ state: "open", relayed_by: "main" }))).toBeNull();
    expect(relayedNote(ask())).toBeNull();
    expect(relayedNote(null)).toBeNull();
  });
});

describe("canReopen", () => {
  it("follows the daemon's can_reopen alone", () => {
    expect(canReopen(ask({ can_reopen: true }))).toBe(true);
    expect(canReopen(ask({ can_reopen: false }))).toBe(false);
    expect(canReopen(null)).toBe(false);
  });
});

describe("reopenFailureText", () => {
  const refusal = (code: string): ApiError => new ApiError(code, "refused");

  it("words ask_still_open", () => {
    expect(reopenFailureText(refusal("ask_still_open"))).toBe(
      "This ask waits for an answer already.",
    );
  });

  it("falls back to the shared sentences for other codes and for no code", () => {
    expect(reopenFailureText(refusal("message_not_found"))).toBe(
      "The message this replies to does not exist.",
    );
    expect(reopenFailureText(new Error("offline"))).toBe(
      "The request did not reach the daemon. Try again.",
    );
  });
});
