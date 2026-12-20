// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { keys } from "@/api/keys";
import type { RoleEntry, WorkerList } from "@/api/workers";
import { liveStatusStore } from "@/live/status";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { providerAccount, workerList, workerProcess } from "@/test/workers";
import { AgentPanel } from "./AgentPanel";

beforeEach(() => {
  // Radix sizes the checkbox's form input with ResizeObserver, absent in jsdom.
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  liveStatusStore.reset();
});

const reviewer = {
  role: "reviewer",
  runtime: "claude",
  runtime_choices: ["claude", "omp"],
  model: "sonnet",
  cache_ttl: "1h",
  effort: null,
} satisfies RoleEntry;
const original = workerList({
  account: { account: "work-a", accounts: ["work-a"] },
  providers: [
    providerAccount("anthropic", "work-a", ["work-a"]),
    providerAccount("openai-codex", "gpt-1", ["gpt-1", "gpt-2"]),
  ],
  roles: [
    {
      role: "main",
      runtime: "claude",
      runtime_choices: ["claude"],
      model: null,
      cache_ttl: "1h",
      effort: null,
    },
    {
      role: "task_worker",
      runtime: "claude",
      runtime_choices: ["claude"],
      model: "opus",
      cache_ttl: "1h",
      effort: null,
    },
    reviewer,
  ],
});
const WORKERS = "GET /api/v1/projects/demo/workers";
const SAVE = "PUT /api/v1/projects/demo/agent-settings";

async function show(list: WorkerList, canWrite = true) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  client.setQueryData(keys.workers("demo"), list);
  const root = createRootRoute({
    component: () => (
      <AgentPanel slug="demo" canWrite={canWrite} className="" />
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
  const save = await screen.findByRole<HTMLButtonElement>("button", {
    name: "Save changes",
  });
  const runtime = screen.getByLabelText<HTMLSelectElement>("Reviewer runtime");
  return { client, save, runtime };
}

describe("AgentPanel", () => {
  it("saves the compact team with a pending state and shows the mode only after the daemon answers", async () => {
    let answer!: () => void;
    const response = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const chosen = {
      mode: "compact",
      set_by: "human:ana",
      set_at: 1_760_000_000_000,
    } as const;
    const calls = stubFetch({
      "PUT /api/v1/projects/demo/team-mode": async () => {
        await response;
        return { body: chosen };
      },
      [WORKERS]: { body: { ...original, team: chosen } },
    });
    await show(original);
    const box = screen.getByRole<HTMLButtonElement>("checkbox", {
      name: /Compact team/,
    });
    expect(box.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByText(/Standard team · the default/)).toBeTruthy();
    await userEvent.click(box);
    expect(await screen.findByText("Saving the team mode…")).toBeTruthy();
    expect(box.disabled).toBe(true);
    expect(box.getAttribute("aria-checked")).toBe("false");
    answer();
    await waitFor(() => {
      expect(box.getAttribute("aria-checked")).toBe("true");
    });
    expect(
      await screen.findByText(/Compact team · chosen by ana/),
    ).toBeTruthy();
    expect(
      calls.filter((call) => call.method === "PUT").map((call) => call.body),
    ).toEqual([{ mode: "compact" }]);
  });

  it("turns knowledge on with a pending state", async () => {
    let answer!: () => void;
    const response = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const on = {
      enabled: true,
      set_by: "human:ana",
      set_at: 1_760_000_000_000,
    };
    const calls = stubFetch({
      "PUT /api/v1/projects/demo/knowledge-switch": async () => {
        await response;
        return { body: on };
      },
      [WORKERS]: { body: { ...original, knowledge: on } },
    });
    await show(original);
    const box = screen.getByRole<HTMLButtonElement>("checkbox", {
      name: /^Knowledge/,
    });
    expect(screen.getByText(/Off · the default/)).toBeTruthy();
    await userEvent.click(box);
    expect(
      await screen.findByText("Saving the knowledge setting…"),
    ).toBeTruthy();
    expect(box.disabled).toBe(true);
    expect(box.getAttribute("aria-checked")).toBe("false");
    answer();
    await waitFor(() => {
      expect(box.getAttribute("aria-checked")).toBe("true");
    });
    expect(await screen.findByText(/On · chosen by ana/)).toBeTruthy();
    expect(
      calls.filter((call) => call.method === "PUT").map((call) => call.body),
    ).toEqual([{ enabled: true }]);
  });

  it("shows a refused team mode choice and keeps the saved mode", async () => {
    stubFetch({
      "PUT /api/v1/projects/demo/team-mode": errorReply(
        401,
        "human_name_required",
      ),
      [WORKERS]: { body: original },
    });
    await show(original);
    const box = screen.getByRole<HTMLButtonElement>("checkbox", {
      name: /Compact team/,
    });
    await userEvent.click(box);
    await waitFor(() => {
      expect(box.disabled).toBe(false);
    });
    expect(box.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByRole("alert")).toBeTruthy();
  });

  it("keeps personal main independent and confirms the exact destination before saving only edited roles", async () => {
    // The web target is ES2023; Promise.withResolvers needs ES2024.
    let answer!: () => void;
    const response = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const chosen = "openai-codex/gpt-7-mini";
    const saved = original.roles.map((entry) =>
      entry.role === "reviewer"
        ? { ...entry, runtime: "omp" as const, model: chosen }
        : entry,
    );
    const calls = stubFetch({
      [SAVE]: async () => {
        await response;
        return { body: saved };
      },
      [WORKERS]: { body: { ...original, roles: saved } },
    });
    const { save, runtime } = await show(original);
    expect(screen.getByText(/Personal session/)).toBeTruthy();
    expect(screen.queryByLabelText("Main agent model")).toBeNull();
    expect(
      [
        ...screen.getByLabelText<HTMLSelectElement>("Task worker runtime")
          .options,
      ].map((option) => option.value),
    ).toEqual(["claude"]);
    await userEvent.selectOptions(runtime, "omp");
    const model = screen.getByLabelText<HTMLInputElement>("Reviewer model");
    expect(model.tagName).toBe("INPUT");
    expect(model.value).toBe("");
    expect(screen.getByText("Enter a model for Reviewer.")).toBeTruthy();
    expect(save.disabled).toBe(true);
    await userEvent.type(model, chosen);
    expect(screen.queryByText(/Enter a model/)).toBeNull();
    expect(
      screen.getByText(
        `Changed · omp · ${chosen} · OpenAI Codex · gpt-1 (omp) · Runtime default effort`,
      ),
    ).toBeTruthy();
    expect(save.disabled).toBe(true);
    await userEvent.click(
      screen.getByRole("checkbox", {
        name: /proposal details and diffs.*Reviewer.*OpenAI Codex · gpt-1/,
      }),
    );
    await userEvent.click(save);
    expect(
      (
        await screen.findByRole<HTMLButtonElement>("button", {
          name: "Saving agent settings…",
        })
      ).disabled,
    ).toBe(true);
    expect(runtime.disabled).toBe(true);
    answer();
    await screen.findByText(/Role settings saved for new assignments/);
    expect(
      calls.filter((call) => call.method !== "GET").map((call) => call.body),
    ).toEqual([
      {
        confirm_provider_change: true,
        roles: [
          {
            role: "reviewer",
            runtime: "omp",
            model: chosen,
            effort: null,
            expected_runtime: "claude",
            expected_model: "sonnet",
            expected_effort: null,
            expected_account: "gpt-1",
          },
        ],
      },
    ]);
    expect(runtime.value).toBe("omp");
  });

  it("retains a draft after a stale refusal, but requires fresh consent for a changed login", async () => {
    const calls = stubFetch({
      [SAVE]: errorReply(409, "stale_version"),
      [WORKERS]: {
        body: {
          ...original,
          providers: [
            providerAccount("anthropic", "work-a", ["work-a"]),
            providerAccount("openai-codex", "gpt-2", ["gpt-2"]),
          ],
        },
      },
    });
    const { save, runtime } = await show(original);
    await userEvent.selectOptions(runtime, "omp");
    await userEvent.type(
      screen.getByLabelText("Reviewer model"),
      "openai-codex/gpt-6.3-astra",
    );
    await userEvent.click(
      screen.getByRole("checkbox", { name: /proposal details/ }),
    );
    await userEvent.click(save);
    await screen.findByText(/stale_version/);
    expect(runtime.value).toBe("omp");
    expect(save.disabled).toBe(true);
    await userEvent.click(
      screen.getByRole("button", { name: "Review latest choices" }),
    );
    const consent = screen.getByRole("checkbox", {
      name: /OpenAI Codex · gpt-2/,
    });
    expect(consent.getAttribute("aria-checked")).toBe("false");
    expect(save.disabled).toBe(true);
    expect(calls.filter((call) => call.method === "PUT")).toHaveLength(1);
  });

  it("prevents an unavailable route, a conflicting reviewer configuration and offline or unsigned edits", async () => {
    const gone = await show({
      ...original,
      providers: [
        // A Claude Code login cannot serve an omp role on Anthropic.
        providerAccount("anthropic", "work-a", ["work-a"]),
        providerAccount("openai-codex", "gone", ["gpt-2"]),
      ],
    });
    // Until the model names a provider, no login blocks omp.
    expect(
      screen.getByRole<HTMLOptionElement>("option", { name: "omp" }).disabled,
    ).toBe(false);
    await userEvent.selectOptions(gone.runtime, "omp");
    const model = screen.getByLabelText<HTMLInputElement>("Reviewer model");
    await userEvent.type(model, "openai-codex/gpt-6.3-astra");
    expect(
      screen.getByText(/Choose an available OpenAI Codex login/),
    ).toBeTruthy();
    expect(model.disabled).toBe(false);
    await userEvent.clear(model);
    await userEvent.type(model, "anthropic/claude-opus-5-5");
    expect(
      screen.getByText(
        /work-a has no omp login\. Add one with fld account login work-a --provider anthropic --runtime omp/,
      ),
    ).toBeTruthy();
    cleanup();
    const { client, runtime } = await show(original);
    act(() => {
      client.setQueryData(keys.workers("demo"), {
        ...original,
        roles: [
          { ...reviewer, omp_blocked: "Remove the external MCP server first." },
        ],
      });
    });
    await screen.findByText(/Remove the external MCP/);
    expect(
      screen.getByRole<HTMLOptionElement>("option", { name: "omp" }).disabled,
    ).toBe(true);
    act(() => {
      liveStatusStore.set({ state: "reconnecting" });
    });
    await waitFor(() => {
      expect(runtime.disabled).toBe(true);
    });
    cleanup();
    liveStatusStore.reset();
    const unsigned = await show(original, false);
    expect(unsigned.runtime.disabled).toBe(true);
  });

  it("saves model-only changes to supervised main and task worker together without provider consent", async () => {
    const managed = { ...original, main_supervised: true };
    const saved = managed.roles.map((entry) =>
      entry.role === "reviewer" ? entry : { ...entry, model: "haiku" },
    );
    const calls = stubFetch({
      [SAVE]: { body: saved },
      [WORKERS]: { body: { ...managed, roles: saved } },
    });
    const { save } = await show(managed);
    await userEvent.selectOptions(
      screen.getByLabelText("Main agent model"),
      "haiku",
    );
    await userEvent.selectOptions(
      screen.getByLabelText("Task worker model"),
      "haiku",
    );
    expect(
      screen.queryByRole("checkbox", { name: /proposal details/ }),
    ).toBeNull();
    await userEvent.click(save);
    await screen.findByText(/Role settings saved for new assignments/);
    expect(calls.find((call) => call.method === "PUT")?.body).toMatchObject({
      confirm_provider_change: false,
      roles: [
        {
          role: "main",
          model: "haiku",
          expected_model: null,
          expected_account: "work-a",
        },
        {
          role: "task_worker",
          model: "haiku",
          expected_model: "opus",
          expected_account: "work-a",
        },
      ],
    });
  });

  it("saves an effort-only change without provider consent and offers only the runtime's efforts", async () => {
    const saved = original.roles.map((entry) =>
      entry.role === "task_worker"
        ? { ...entry, effort: "medium" as const }
        : entry,
    );
    const calls = stubFetch({
      [SAVE]: { body: saved },
      [WORKERS]: { body: { ...original, roles: saved } },
    });
    const { save } = await show(original);
    const effort =
      screen.getByLabelText<HTMLSelectElement>("Task worker effort");
    expect([...effort.options].map((option) => option.value)).toEqual([
      "",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ]);
    await userEvent.selectOptions(effort, "medium");
    expect(
      screen.getByText(/Changed · Claude Code · opus .* · Effort medium/),
    ).toBeTruthy();
    expect(
      screen.queryByRole("checkbox", { name: /proposal details/ }),
    ).toBeNull();
    await userEvent.click(save);
    await screen.findByText(/Role settings saved for new assignments/);
    expect(calls.find((call) => call.method === "PUT")?.body).toEqual({
      confirm_provider_change: false,
      roles: [
        {
          role: "task_worker",
          runtime: "claude",
          model: "opus",
          effort: "medium",
          expected_runtime: "claude",
          expected_model: "opus",
          expected_effort: null,
          expected_account: "work-a",
        },
      ],
    });
  });
  it("retries an agent's failed launch in a new session, pending until the daemon answers, and links a missing login to Accounts", async () => {
    let answer!: () => void;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const broken = workerList({
      ...original,
      providers: [
        providerAccount("anthropic", "work-a", ["work-a"]),
        providerAccount("openai-codex", "gpt-9", ["gpt-1"]),
      ],
      roles: original.roles.map((entry) =>
        entry.role === "reviewer"
          ? { ...entry, runtime: "omp" as const, model: "openai-codex/astra" }
          : entry,
      ),
      workers: [
        workerProcess("web-1", {
          role: "task_worker",
          state: "failed",
          failed_reason: "spawn",
        }),
        workerProcess("review-1", { role: "reviewer", waits_for: "login" }),
      ],
    });
    const calls = stubFetch({
      [WORKERS]: { body: broken },
      "POST /api/v1/projects/demo/workers/web-1/restart": async () => {
        await answered;
        return { body: workerProcess("web-1", { role: "task_worker" }) };
      },
    });
    await show(broken);
    expect(screen.getByText(/Launch failed \(spawn\)/)).toBeTruthy();
    expect(screen.getByText(/Waits for a working login/)).toBeTruthy();
    const links = screen.getAllByRole("link", { name: "Open Accounts" });
    // The reviewer's blocked role and its waiting agent each link to Accounts.
    expect(links).toHaveLength(2);
    expect(links[0]?.getAttribute("href")).toBe("/p/demo/settings#accounts");
    expect(
      screen.queryByRole("button", {
        name: "Retry in a new session: review-1",
      }),
    ).toBeNull();
    await userEvent.click(
      screen.getByRole("button", { name: "Retry in a new session: web-1" }),
    );
    expect(
      await screen.findByRole("button", { name: "Retrying web-1…" }),
    ).toBeTruthy();
    expect(calls.some((call) => call.path.endsWith("/web-1/restart"))).toBe(
      true,
    );
    answer();
    await screen.findByRole("button", {
      name: "Retry in a new session: web-1",
    });
  });
});
