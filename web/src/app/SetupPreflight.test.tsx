// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { keys } from "../api/keys";
import { sessionQuery } from "../api/queries";
import { errorReply, stubFetch } from "../test/stubFetch";
import { SetupPreflight } from "./SetupPreflight";
import type { SetupView } from "./setupPreflightModel";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const SESSION = "GET /api/v1/session";
const RUN = "POST /api/v1/projects/demo/setup-preflight/runs";
const OVERRIDE = "POST /api/v1/projects/demo/setup-preflight/override";
const NAMED = { body: { human: "tanim", authenticated: true } };

const FAILED: SetupView = {
  log: "$ make setup\nerror: .env not found\n",
  actions: ["run_setup_again", "let_starts_continue"],
};

function show(setup: SetupView = FAILED) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const invalidated = vi.spyOn(client, "invalidateQueries");
  render(
    <QueryClientProvider client={client}>
      <SetupPreflight slug="demo" setup={setup} />
    </QueryClientProvider>,
  );
  return { client, invalidated };
}

/** A reply the test holds back until it calls `answer`. */
function held(reply: { status: number; body: unknown }) {
  let answer: () => void = () => {};
  const answered = new Promise<void>((resolve) => {
    answer = resolve;
  });
  return {
    route: async () => {
      await answered;
      return reply;
    },
    answer: () => {
      answer();
    },
  };
}

const button = (name: string) =>
  screen.getByRole<HTMLButtonElement>("button", { name });

describe("SetupPreflight", () => {
  it("shows the lines of the log's end in the mono face, in a region the keyboard reaches", async () => {
    stubFetch({ [SESSION]: NAMED });
    show();
    const log = screen.getByRole("region", { name: "End of the setup log" });
    expect(log.tabIndex).toBe(0);
    expect(
      [...log.querySelectorAll("code")].map((line) => line.textContent),
    ).toEqual(["$ make setup", "error: .env not found"]);
    expect(log.querySelector("ol")?.className).toContain("font-mono");
    await screen.findByRole("button", { name: "Run setup again" });
  });

  it("opens the log at its last line", () => {
    const height = vi
      .spyOn(Element.prototype, "scrollHeight", "get")
      .mockReturnValue(600);
    stubFetch({ [SESSION]: NAMED });
    show();
    expect(
      screen.getByRole("region", { name: "End of the setup log" }).scrollTop,
    ).toBe(600);
    height.mockRestore();
  });

  it("says so when the setup wrote no output", () => {
    stubFetch({ [SESSION]: NAMED });
    show({ log: null, actions: [] });
    expect(screen.getByText("The setup wrote no output.")).toBeTruthy();
    expect(screen.queryByRole("region")).toBeNull();
  });

  it("offers no action to a browser that names no person", async () => {
    stubFetch({ [SESSION]: { body: { human: null, authenticated: true } } });
    const { client } = show();
    await waitFor(() => {
      expect(client.getQueryData(sessionQuery().queryKey)).toBeDefined();
    });
    expect(screen.queryByRole("button")).toBeNull();
  });

  for (const action of [
    {
      name: "Run setup again",
      other: "Let starts continue",
      pending: "Starting the setup…",
      route: RUN,
      status: 202,
      done: "fold started the setup of main r12 again. A pass ends this item.",
    },
    {
      name: "Let starts continue",
      other: "Run setup again",
      pending: "Letting starts continue…",
      route: OVERRIDE,
      status: 200,
      done: "Task workers can start although the setup of main r12 failed.",
    },
  ]) {
    it(`${action.name}: stays pending until the daemon answers, then shows the result and reads Needs you again`, async () => {
      const reply = held({ status: action.status, body: { revision: "r12" } });
      const calls = stubFetch({
        [SESSION]: NAMED,
        [action.route]: reply.route,
      });
      const { invalidated } = show();
      await userEvent.click(
        await screen.findByRole("button", { name: action.name }),
      );
      expect(button(action.pending).disabled).toBe(true);
      expect(button(action.pending).getAttribute("aria-busy")).toBe("true");
      expect(button(action.other).disabled).toBe(true);
      expect(screen.queryByRole("status")).toBeNull();
      reply.answer();
      expect((await screen.findByRole("status")).textContent).toBe(action.done);
      expect(button(action.name).disabled).toBe(false);
      expect(button(action.other).disabled).toBe(false);
      expect(
        calls
          .filter((call) => call.method === "POST")
          .map((call) => `${call.method} ${call.path}`),
      ).toEqual([action.route]);
      expect(invalidated.mock.calls.map((c) => c[0]?.queryKey)).toContainEqual(
        keys.needsYou("demo"),
      );
    });
  }

  it("shows a refused action with its code and reads Needs you again", async () => {
    stubFetch({
      [SESSION]: NAMED,
      [RUN]: errorReply(409, "setup_preflight_running"),
    });
    const { invalidated } = show();
    await userEvent.click(
      await screen.findByRole("button", { name: "Run setup again" }),
    );
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("The setup runs now.");
    expect(alert.textContent).toContain("setup_preflight_running");
    expect(screen.queryByRole("status")).toBeNull();
    expect(button("Run setup again").disabled).toBe(false);
    expect(invalidated.mock.calls.map((c) => c[0]?.queryKey)).toContainEqual(
      keys.needsYou("demo"),
    );
  });
});
