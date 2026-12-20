// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ComponentProps } from "react";
import { keys } from "../api/keys";
import { sessionQuery } from "../api/queries";
import type { WorkerList } from "../api/workers";
import { errorReply, stubFetch } from "../test/stubFetch";
import { providerAccount, workerList, workerProcess } from "../test/workers";
import { LimitActions } from "./LimitActions";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const SESSION = "GET /api/v1/session";
const CHOOSE = "PUT /api/v1/projects/demo/account";

function show(
  accounts: readonly string[] = ["work-b", "personal"],
  list?: WorkerList,
  props: Partial<ComponentProps<typeof LimitActions>> = {},
) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  if (list) client.setQueryData(keys.workers("demo"), list);
  const invalidated = vi.spyOn(client, "invalidateQueries");
  const root = createRootRoute({
    component: () => (
      <LimitActions
        slug="demo"
        provider="anthropic"
        selected="work-a"
        accounts={accounts}
        {...props}
      />
    ),
  });
  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { client, invalidated, router };
}

/** The control's opener, which opens the list. */
function opener(): HTMLButtonElement {
  const found = screen
    .getAllByRole<HTMLButtonElement>("button")
    .find((button) => button.getAttribute("aria-haspopup") === "menu");
  if (found === undefined) {
    throw new Error("no Switch account opener");
  }
  return found;
}

/** Opens the list and gives the words of its entries. */
async function openList(): Promise<string[]> {
  await userEvent.click(
    await screen.findByRole("button", { name: "Switch account" }),
  );
  return (await screen.findAllByRole("menuitem")).map(
    (item) => item.textContent,
  );
}

describe("LimitActions", () => {
  it("offers one target in the list under Switch account, by its name only, and no separate switch button", async () => {
    stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
    });
    show(["default"]);
    await screen.findByRole("button", { name: "Switch account" });
    expect(screen.getAllByRole("button")).toHaveLength(1);
    expect(opener().className).toContain("w-switch-account");
    expect(await openList()).toEqual(["default"]);
    expect(screen.getByRole("menu").className).toContain(
      "min-w-(--radix-dropdown-menu-trigger-width)",
    );
  });

  it("switches at once to the chosen account of two and stays pending on the opener until the daemon answers", async () => {
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const calls = stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
      [CHOOSE]: async () => {
        await answered;
        return {
          body: { account: "work-b", accounts: ["personal", "work-b"] },
        };
      },
    });
    show();
    expect(await openList()).toEqual(["work-b", "personal"]);
    await userEvent.click(screen.getByRole("menuitem", { name: "work-b" }));
    expect(
      await screen.findByRole("button", { name: "Switching to work-b…" }),
    ).toBeTruthy();
    expect(opener().disabled).toBe(true);
    await waitFor(() => {
      expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
        provider: "anthropic",
        expected_account: "work-a",
        account: "work-b",
      });
    });
    answer();
    await screen.findByRole("button", { name: "Switch account" });
    expect(opener().disabled).toBe(false);
  });

  it("shows a refused switch with its code and reads the item and the accounts again", async () => {
    stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
      [CHOOSE]: errorReply(404, "account_not_found"),
    });
    const { invalidated } = show();
    await openList();
    await userEvent.click(screen.getByRole("menuitem", { name: "personal" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("unavailable");
    expect(alert.textContent).toContain("account_not_found");
    const keysRead = invalidated.mock.calls.map((call) => call[0]?.queryKey);
    expect(keysRead).toContainEqual(keys.needsYou("demo"));
    expect(keysRead).toContainEqual(keys.workers("demo"));
    expect(opener().textContent).toBe("Switch account");
    expect(opener().disabled).toBe(false);
  });

  it("lists three or more targets in the same list, default by its name", async () => {
    stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
    });
    show(["default", "work-b", "work-c", "personal"]);
    expect(await openList()).toEqual([
      "default",
      "work-b",
      "work-c",
      "personal",
    ]);
  });

  it("offers no switch without a target or to a browser that names no person", async () => {
    stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
    });
    const { client } = show([]);
    await waitFor(() => {
      expect(client.getQueryData(sessionQuery().queryKey)).toBeDefined();
    });
    expect(screen.queryByRole("button", { name: /Switch/ })).toBeNull();
    cleanup();
    stubFetch({ [SESSION]: { body: { human: null, authenticated: true } } });
    const other = show().client;
    await waitFor(() => {
      expect(other.getQueryData(sessionQuery().queryKey)).toBeDefined();
    });
    expect(screen.queryByRole("button", { name: /Switch/ })).toBeNull();
  });
  it("labels each target, shows an expired login disabled with its reason, keeps a long name whole, and counts the waits", async () => {
    stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
    });
    const long =
      "a-very-long-login-name-for-the-second-subscription-of-the-team";
    const verified = {
      state: "active" as const,
      state_since: null,
      verified_at: 1_760_000_000_000,
    };
    const claude = (
      status = verified,
      kind: "setup_token" | "native" = "setup_token",
    ) => ({
      kind,
      runtime: "claude" as const,
      paid_check: true,
      status,
    });
    const view = {
      ...providerAccount("anthropic", "work-a", ["work-a", long, "expired"]),
      choices: [
        {
          name: "work-a",
          runtimes: ["claude" as const],
          usable: true,
          logins: [claude()],
        },
        {
          name: long,
          runtimes: ["claude" as const],
          usable: true,
          logins: [claude(verified, "native")],
        },
        {
          name: "expired",
          runtimes: ["claude" as const],
          usable: true,
          logins: [claude()],
        },
      ],
    };
    const list = workerList({
      providers: [view],
      workers: [
        workerProcess("web-1", {
          role: "task_worker",
          waits_for: "usage_limit",
        }),
        workerProcess("review-1", {
          role: "reviewer",
          route: {
            account: "work-a",
            native: false,
            running: true,
            runtime: "claude",
          },
        }),
      ],
    });
    // The daemon offers only the long name: it saw the login of `expired` refused.
    show([long], list, {
      waiting: ["web-1"],
      wait: { reset: null, login: false },
    });
    expect(
      await screen.findByText("1 task worker waits. 1 reviewer still works."),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "To wait, do nothing. fold tries the waiting turns on work-a again after the reset.",
      ),
    ).toBeTruthy();
    const manage = screen.getByRole("link", { name: "Manage logins" });
    expect(manage.getAttribute("href")).toBe("/p/demo/settings#accounts");
    expect(await openList()).toEqual([
      `${long} Eligible · new session`,
      "expired Needs sign-in",
    ]);
    const expired = screen.getByRole("menuitem", { name: /expired/ });
    expect(expired.getAttribute("aria-disabled")).toBe("true");
  });

  it("shows a partial switch's progress and retries only the failed agents, pending until the daemon answers", async () => {
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const view = {
      ...providerAccount("anthropic", "work-a", ["work-a", "work-b"]),
      switch: {
        previous: "work-b",
        by: "human:ana",
        selected_at: 1_760_000_000_000,
        result: "partially_applied" as const,
        agents: [
          { name: "review-1", outcome: "failed" as const, reason: "spawn" },
          { name: "web-1", outcome: "applied" as const, reason: null },
        ],
      },
    };
    const calls = stubFetch({
      [SESSION]: { body: { human: "tanim", authenticated: true } },
      "POST /api/v1/projects/demo/account/retry": async () => {
        await answered;
        return { body: view };
      },
    });
    show(["work-b"], workerList({ providers: [view] }));
    expect(
      await screen.findByText(
        "Partially applied · 1 of 2 moved to work-a · 1 failed",
      ),
    ).toBeTruthy();
    await userEvent.click(
      await screen.findByRole("button", { name: "Retry failed" }),
    );
    expect(
      await screen.findByRole("button", {
        name: "Retrying the failed agents…",
      }),
    ).toBeTruthy();
    expect(opener().disabled).toBe(true);
    await waitFor(() => {
      expect(
        calls.find((call) => call.path.endsWith("/account/retry"))?.body,
      ).toEqual({
        provider: "anthropic",
        expected_account: "work-a",
        agents: ["review-1"],
      });
    });
    answer();
    await screen.findByRole("button", { name: "Retry failed" });
  });
});
