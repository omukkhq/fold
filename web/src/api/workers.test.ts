import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "@/test/stubFetch";
import {
  needsItem,
  permissionQuestion,
  workerList,
  workerProcess,
} from "@/test/workers";
import { isApiError } from "./errors";
import {
  answerWorkerQuestion,
  listNeedsYou,
  listWorkerQuestions,
  listWorkers,
  overrideSetupPreflight,
  restartWorker,
  runSetupPreflightAgain,
  setProjectAccount,
  setTeamMode,
  startWorker,
  stopWorker,
} from "./workers";

afterEach(() => {
  vi.unstubAllGlobals();
});

const BASE = "/api/v1/projects/demo";

describe("workers", () => {
  it("lists, starts and stops workers", async () => {
    const list = workerList({ workers: [workerProcess("web-lead")] });
    const calls = stubFetch({
      [`GET ${BASE}/workers`]: { body: list },
      [`POST ${BASE}/workers`]: {
        status: 201,
        body: workerProcess("web-lead", { state: "starting" }),
      },
      [`POST ${BASE}/workers/web-lead/stop`]: {
        body: workerProcess("web-lead", { state: "stopping" }),
      },
    });
    expect(await listWorkers("demo")).toEqual(list);
    const started = await startWorker("demo", {
      role: "area_lead",
      area: "web",
    });
    expect(started.state).toBe("starting");
    expect(calls[1]?.body).toEqual({ role: "area_lead", area: "web" });
    expect((await stopWorker("demo", "web-lead")).state).toBe("stopping");
  });

  it("chooses the team mode and passes a refusal on with its code", async () => {
    const chosen = { mode: "compact", set_by: "human:ana", set_at: 5 } as const;
    const calls = stubFetch({ [`PUT ${BASE}/team-mode`]: { body: chosen } });
    expect(await setTeamMode("demo", "compact")).toEqual(chosen);
    expect(calls[0]?.body).toEqual({ mode: "compact" });
    stubFetch({
      [`PUT ${BASE}/team-mode`]: errorReply(401, "human_name_required"),
    });
    const refused: unknown = await setTeamMode("demo", "standard").catch(
      (error: unknown) => error,
    );
    expect(isApiError(refused, "human_name_required")).toBe(true);
  });

  it("chooses the project's account by name and refuses an unknown one", async () => {
    const calls = stubFetch({
      [`PUT ${BASE}/account`]: {
        body: { account: "work-b", accounts: ["work-a", "work-b"] },
      },
    });
    expect(await setProjectAccount("demo", { account: "work-b" })).toEqual({
      account: "work-b",
      accounts: ["work-a", "work-b"],
    });
    expect(calls[0]?.body).toEqual({ account: "work-b" });
    stubFetch({
      [`PUT ${BASE}/account`]: errorReply(404, "account_not_found"),
    });
    const refused = await setProjectAccount("demo", { account: "gone" }).catch(
      (error: unknown) => error,
    );
    expect(isApiError(refused, "account_not_found")).toBe(true);
  });

  it("runs the setup preflight again and overrides a failed one, each with the revision, and passes refusals on", async () => {
    const calls = stubFetch({
      [`POST ${BASE}/setup-preflight/runs`]: {
        status: 202,
        body: { revision: "r12" },
      },
      [`POST ${BASE}/setup-preflight/override`]: { body: { revision: "r11" } },
    });
    expect(await runSetupPreflightAgain("demo")).toEqual({ revision: "r12" });
    expect(await overrideSetupPreflight("demo")).toEqual({ revision: "r11" });
    expect(calls.map((call) => call.method)).toEqual(["POST", "POST"]);
    stubFetch({
      [`POST ${BASE}/setup-preflight/runs`]: errorReply(
        409,
        "setup_preflight_running",
      ),
    });
    const refused = await runSetupPreflightAgain("demo").catch(
      (error: unknown) => error,
    );
    expect(isApiError(refused, "setup_preflight_running")).toBe(true);
  });

  it("starts a worker in a new session with the instructions", async () => {
    const calls = stubFetch({
      [`POST ${BASE}/workers/web-lead/restart`]: {
        body: workerProcess("web-lead", { state: "starting" }),
      },
    });
    const restarted = await restartWorker("demo", "web-lead", {
      instructions: "Plan again.",
    });
    expect(restarted.state).toBe("starting");
    expect(calls[0]?.body).toEqual({ instructions: "Plan again." });
  });

  it("rejects a refused start with its code", async () => {
    stubFetch({ [`POST ${BASE}/workers`]: errorReply(409, "area_has_lead") });
    await expect(
      startWorker("demo", { role: "area_lead", area: "web" }),
    ).rejects.toSatisfy((e: unknown) => isApiError(e, "area_has_lead"));
  });
});

describe("questions", () => {
  it("lists the open questions and sends an answer", async () => {
    const question = permissionQuestion();
    const calls = stubFetch({
      [`GET ${BASE}/worker-questions`]: { body: { items: [question] } },
      [`POST ${BASE}/worker-questions/pq-3/answer`]: {
        body: {
          ...question,
          answer: {
            behavior: "deny",
            answered_by: "human:tanim",
            message: null,
            answered_at: 2,
          },
        },
      },
    });
    expect(await listWorkerQuestions("demo")).toEqual([question]);
    const answered = await answerWorkerQuestion("demo", "pq-3", "deny");
    expect(answered.answer?.behavior).toBe("deny");
    expect(calls[1]?.body).toEqual({ behavior: "deny" });
  });

  it("lists what needs a human", async () => {
    const item = needsItem();
    stubFetch({ [`GET ${BASE}/needs-you`]: { body: { items: [item] } } });
    expect(await listNeedsYou("demo")).toEqual({ items: [item] });
  });
});
