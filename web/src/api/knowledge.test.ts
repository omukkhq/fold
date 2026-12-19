import { afterEach, describe, expect, it, vi } from "vitest";
import { knowledgeEntry } from "@/test/knowledge";
import { errorReply, stubFetch } from "@/test/stubFetch";
import { isApiError } from "./errors";
import {
  decideKnowledge,
  listKnowledge,
  setKnowledgeSwitch,
} from "./knowledge";

afterEach(() => {
  vi.unstubAllGlobals();
});

const BASE = "/api/v1/projects/demo/knowledge";

describe("knowledge", () => {
  it("lists the entries and sends a decision with its body", async () => {
    const list = { entries: [knowledgeEntry()], matched: 1 };
    const decided = knowledgeEntry({ status: "verified" });
    const calls = stubFetch({
      [`GET ${BASE}`]: { body: list },
      [`POST ${BASE}/K-1/decision`]: { body: decided },
    });
    expect(await listKnowledge("demo")).toEqual(list);
    expect(
      await decideKnowledge("demo", "K-1", {
        action: "verify",
        superseded_by: null,
        reason: null,
      }),
    ).toEqual(decided);
    expect(calls[1]?.body).toEqual({
      action: "verify",
      superseded_by: null,
      reason: null,
    });
  });

  it("turns knowledge on", async () => {
    const on = { enabled: true, set_by: "human:ana", set_at: 5 };
    const calls = stubFetch({
      "PUT /api/v1/projects/demo/knowledge-switch": { body: on },
    });
    expect(await setKnowledgeSwitch("demo", true)).toEqual(on);
    expect(calls[0]?.body).toEqual({ enabled: true });
  });

  it("passes a refusal on with its code", async () => {
    stubFetch({
      [`POST ${BASE}/K-1/decision`]: errorReply(409, "knowledge_closed"),
    });
    const refused: unknown = await decideKnowledge("demo", "K-1", {
      action: "retire",
    }).catch((error: unknown) => error);
    expect(isApiError(refused, "knowledge_closed")).toBe(true);
  });
});
