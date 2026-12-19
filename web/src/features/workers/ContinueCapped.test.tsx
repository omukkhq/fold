// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { workerProcess } from "@/test/workers";
import { ContinueCapped } from "./ContinueCapped";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const URL = "POST /api/v1/projects/demo/workers/web-lead/continue";

function show() {
  const client = new QueryClient({
    defaultOptions: { mutations: { retry: false } },
  });
  render(
    <QueryClientProvider client={client}>
      <ContinueCapped slug="demo" name="web-lead" />
    </QueryClientProvider>,
  );
}

describe("ContinueCapped", () => {
  it("continues the worker in its own session and stays pending until the daemon answers, beside a restart", async () => {
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const calls = stubFetch({
      [URL]: async () => {
        await answered;
        return { body: workerProcess("web-lead", { state: "working" }) };
      },
    });
    show();
    expect(
      screen.getByRole("button", { name: "Restart web-lead in a new session" }),
    ).toBeTruthy();
    fireEvent.click(
      screen.getByRole("button", {
        name: "Continue web-lead in its own session",
      }),
    );
    expect(await screen.findByText("Continuing…")).toBeTruthy();
    answer();
    expect(await screen.findByText("Continue web-lead")).toBeTruthy();
    expect(calls).toHaveLength(1);
  });

  it("says why the daemon refused the continue", async () => {
    stubFetch({ [URL]: errorReply(400, "invalid_request") });
    show();
    fireEvent.click(
      screen.getByRole("button", {
        name: "Continue web-lead in its own session",
      }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "did not stop at a spend limit",
    );
  });
});
