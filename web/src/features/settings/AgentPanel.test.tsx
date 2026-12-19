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
import type { WorkerList } from "@/api/workers";
import { liveStatusStore } from "@/live/status";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { providerAccount, workerList } from "@/test/workers";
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
  model: "sonnet",
  cache_ttl: "1h",
  effort: null,
} as const;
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
      model: null,
      cache_ttl: "1h",
      effort: null,
    },
    {
      role: "task_worker",
      runtime: "claude",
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
    await userEvent.click(screen.getByRole("checkbox"));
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
    expect(screen.queryByRole("checkbox")).toBeNull();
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
    expect(screen.queryByRole("checkbox")).toBeNull();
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
});
