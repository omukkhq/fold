// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import type { MessageAsk } from "@/api/messages";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { AskStatus } from "./AskStatus";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const ASK = `m-${String(31)}`;
const ROUTE = `POST /api/v1/projects/demo/asks/${ASK}/reopen`;

const ask = (fields: Partial<MessageAsk> = {}): MessageAsk => ({
  state: "answered",
  can_reopen: true,
  relayed_by: null,
  user_words: null,
  ...fields,
});

function setup(value: MessageAsk | null): {
  client: QueryClient;
  update: (next: MessageAsk | null) => void;
} {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const view = (next: MessageAsk | null) => (
    <QueryClientProvider client={client}>
      <AskStatus slug="demo" id={ASK} ask={next} />
    </QueryClientProvider>
  );
  const { rerender } = render(view(value));
  return {
    client,
    update: (next) => {
      rerender(view(next));
    },
  };
}

describe("AskStatus", () => {
  it("quotes the user's words as plain text under the relayed label", () => {
    setup(
      ask({
        relayed_by: "main",
        user_words: "<img src=x onerror=alert(1)> use SQLite",
        can_reopen: false,
      }),
    );
    expect(screen.getByText("Answer relayed by main")).toBeTruthy();
    const quote = screen.getByText(/use SQLite/);
    expect(quote.tagName).toBe("BLOCKQUOTE");
    expect(quote.querySelector("img")).toBeNull();
    expect(screen.queryByRole("button", { name: "Reopen" })).toBeNull();
  });

  it("shows a closure that main relayed without words", () => {
    setup(ask({ state: "closed", relayed_by: "main", can_reopen: false }));
    expect(screen.getByText("Closure relayed by main")).toBeTruthy();
    expect(screen.queryByRole("blockquote")).toBeNull();
  });

  it("shows nothing for an ask that waits or when the daemon says no", () => {
    setup(ask({ state: "open", can_reopen: false }));
    expect(screen.queryByRole("button")).toBeNull();
    expect(document.body.textContent).toBe("");
  });

  it("calls the reopen route and reads the asks again while it is pending", async () => {
    const calls = stubFetch({ [ROUTE]: { body: { reopened: ASK } } });
    const { client } = setup(ask());
    const invalidate = vi.spyOn(client, "invalidateQueries");
    await userEvent.click(screen.getByRole("button", { name: "Reopen" }));
    await waitFor(() => {
      expect(calls).toHaveLength(1);
      expect(invalidate).toHaveBeenCalledWith({
        queryKey: keys.messages("demo"),
      });
      expect(invalidate).toHaveBeenCalledWith({
        queryKey: keys.needsYou("demo"),
      });
    });
  });

  it("says that the ask waits already when the daemon refuses with ask_still_open", async () => {
    stubFetch({ [ROUTE]: errorReply(409, "ask_still_open") });
    setup(ask());
    await userEvent.click(screen.getByRole("button", { name: "Reopen" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("This ask waits for an answer already.");
  });

  it("keeps the ask_still_open sentence under the ask that waits again, and drops it once the ask has an answer", async () => {
    stubFetch({ [ROUTE]: errorReply(409, "ask_still_open") });
    const { update } = setup(ask());
    await userEvent.click(screen.getByRole("button", { name: "Reopen" }));
    await screen.findByRole("alert");
    update(ask({ state: "open", can_reopen: false }));
    expect(screen.getByRole("alert").textContent).toBe(
      "This ask waits for an answer already.",
    );
    update(ask({ state: "answered", can_reopen: true }));
    await waitFor(() => {
      expect(screen.queryByRole("alert")).toBeNull();
    });
    expect(screen.getByRole("button", { name: "Reopen" })).toBeTruthy();
  });
});
