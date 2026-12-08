import { describe, expect, it } from "vitest";
import type { RequestState } from "@/api/requests";
import { requestSummary } from "@/test/requests";
import {
  OLDER_DRAFT_NOTE,
  actionsOnDraft,
  isOlderDraft,
  decisionText,
  isFinal,
  isRequester,
  panelKind,
  pendingText,
  threadClosedText,
  threadTarget,
  versionsNote as versionsNoteSegments,
  viewerText as viewerTextSegments,
  visibleActions,
} from "./actions";
import { segmentsText } from "@/people/segments";

const versionsNote = (...args: Parameters<typeof versionsNoteSegments>) =>
  segmentsText(versionsNoteSegments(...args));

const viewerText = (...args: Parameters<typeof viewerTextSegments>) =>
  segmentsText(viewerTextSegments(...args));

describe("visibleActions", () => {
  const draft = { latest_version: 2 };

  it.each<[RequestState, number | null, string[]]>([
    ["open", null, ["close"]],
    ["drafting", null, ["close"]],
    ["drafting", 1, ["request_changes", "edit", "close"]],
    ["draft_ready", 2, ["approve", "request_changes", "edit", "close"]],
    ["changes_requested", 2, ["request_changes", "edit", "close"]],
    ["approved", 2, []],
    ["closed", 2, []],
  ])(
    "gives a human who may decide a %s request with draft %j the actions %j",
    (state, latest, actions) => {
      const r = requestSummary("RQ-1", { state, latest_version: latest });
      expect(visibleActions(r, true)).toEqual(actions);
    },
  );

  it("offers approve only for a draft that waits, and close in every open state", () => {
    for (const state of [
      "open",
      "drafting",
      "draft_ready",
      "changes_requested",
    ] as const) {
      const r = requestSummary("RQ-1", { state, ...draft });
      expect(visibleActions(r, true).includes("approve"), state).toBe(
        state === "draft_ready",
      );
      expect(visibleActions(r, true), state).toContain("close");
    }
  });

  it("gives no action when the daemon says the human may not decide, or says nothing", () => {
    for (const state of [
      "open",
      "drafting",
      "draft_ready",
      "changes_requested",
      "approved",
      "closed",
    ] as const) {
      const r = requestSummary("RQ-1", { state, ...draft });
      expect(visibleActions(r, false), state).toEqual([]);
      expect(visibleActions(r, undefined), state).toEqual([]);
    }
  });

  it("knows the requester by name, and never by the agent's bare name", () => {
    expect(isRequester(requestSummary("RQ-2"), "tanim")).toBe(true);
    expect(isRequester(requestSummary("RQ-2"), null)).toBe(false);
    expect(
      isRequester(requestSummary("RQ-2", { requester: "backend" }), "backend"),
    ).toBe(false);
  });

  it("knows the final states", () => {
    expect(isFinal("approved")).toBe(true);
    expect(isFinal("closed")).toBe(true);
    expect(isFinal("draft_ready")).toBe(false);
  });
});

describe("texts", () => {
  it("lists what the requester can do", () => {
    const ready = requestSummary("RQ-4", {
      state: "draft_ready",
      latest_version: 1,
    });
    expect(decisionText(ready, visibleActions(ready, true))).toBe(
      "You asked for RQ-4, so you can approve it, ask for changes, edit it or close it. Anyone else sees no actions.",
    );
    const open = requestSummary("RQ-7");
    expect(decisionText(open, ["close"])).toBe(
      "You asked for RQ-7, so you can close it. The cards come once an orchestrator drafts them. Anyone else sees no actions.",
    );
    expect(
      decisionText(
        requestSummary("RQ-8", { requester: "backend" }),
        ["close"],
        false,
        false,
      ),
    ).toBe(
      "The requester of RQ-8 has stopped, so you can close it. The cards come once an orchestrator drafts them.",
    );
    expect(viewerText(requestSummary("RQ-4"))).toBe(
      "Only @tanim can approve, ask for changes, edit or close.",
    );
  });

  it("says fold is saving the decision while an action is pending", () => {
    const ready = requestSummary("RQ-4", {
      state: "draft_ready",
      latest_version: 1,
    });
    expect(decisionText(ready, visibleActions(ready, true), true)).toBe(
      "You asked for RQ-4, so you can approve it, ask for changes, edit it or close it. fold is saving your decision.",
    );
  });

  it("explains approval of versions to the requester and to everyone else", () => {
    const r = requestSummary("RQ-4", { state: "draft_ready" });
    expect(versionsNote(r, "tanim")).toBe(
      "Approval applies to the version you see. If a new version arrives first, fold asks you to look again.",
    );
    expect(versionsNote(r, "omar")).toBe(
      "@tanim approves one version at a time. Each new version starts unapproved.",
    );
    expect(versionsNote(r, null)).toBe(
      "@tanim approves one version at a time. Each new version starts unapproved.",
    );
  });

  it("says what fold is doing while an action is pending", () => {
    const r = requestSummary("RQ-4", {
      state: "draft_ready",
      latest_version: 2,
    });
    expect(pendingText("approve", r, 3)).toMatch(
      /^Waiting for fold to create 3 tasks\./,
    );
    expect(pendingText("approve", r, 1)).toMatch(/create 1 task\./);
    expect(pendingText("request_changes", r, 3)).toMatch(
      /save the comment on v2/,
    );
    expect(pendingText("edit", r, 3)).toMatch(
      /save v3\. The cards and edges stay locked/,
    );
    expect(pendingText("close", r, 3)).toMatch(/close RQ-4/);
    expect(pendingText("edit", requestSummary("RQ-1"), 0)).toMatch(/save v1/);
  });

  it("closes the thread of a final request", () => {
    expect(
      threadClosedText(requestSummary("RQ-1", { state: "approved" })),
    ).toMatch(/approved/);
    expect(
      threadClosedText(requestSummary("RQ-1", { state: "closed" })),
    ).toMatch(/closed/);
    expect(threadClosedText(requestSummary("RQ-1"))).toBeNull();
  });
});

describe("threadTarget", () => {
  it("sends to the drafter, else the requester, else every agent", () => {
    expect(
      threadTarget(requestSummary("RQ-1", { drafter: "backend" }), "tanim"),
    ).toEqual({
      to: undefined,
      label: "@backend",
    });
    expect(threadTarget(requestSummary("RQ-1"), "ana")).toEqual({
      to: ["human:tanim"],
      label: "@tanim",
    });
    expect(threadTarget(requestSummary("RQ-1"), "tanim")).toEqual({
      to: ["all"],
      label: "all agents",
    });
  });
});

describe("panelKind", () => {
  const r = (state: RequestState) => requestSummary("RQ-1", { state });

  it("shows the outcome of a final request whatever can_decide says", () => {
    expect(panelKind(r("approved"), true, false)).toBe("approved");
    expect(panelKind(r("closed"), true, false)).toBe("closed");
    expect(panelKind(r("closed"), false, false)).toBe("closed");
  });

  it.each<RequestState>([
    "open",
    "drafting",
    "draft_ready",
    "changes_requested",
  ])(
    "shows the decide panel or the editor of a %s request only when can_decide is true",
    (state) => {
      expect(panelKind(r(state), true, false)).toBe("decide");
      expect(panelKind(r(state), true, true)).toBe("editing");
      expect(panelKind(r(state), false, false)).toBe("viewer");
      expect(panelKind(r(state), false, true)).toBe("viewer");
      expect(panelKind(r(state), undefined, false)).toBe("viewer");
    },
  );
});

describe("actionsOnDraft", () => {
  const all = ["approve", "request_changes", "edit", "close"] as const;

  it("keeps every action on the latest draft", () => {
    expect(actionsOnDraft(all, 2, 2)).toEqual(all);
    expect(actionsOnDraft(all, null, 2)).toEqual(all);
    expect(actionsOnDraft(all, 1, null)).toEqual(all);
  });

  it("leaves only close on an older draft", () => {
    expect(actionsOnDraft(all, 1, 2)).toEqual(["close"]);
    expect(actionsOnDraft([], 1, 2)).toEqual([]);
    expect(isOlderDraft(1, 2)).toBe(true);
    expect(OLDER_DRAFT_NOTE).toContain("older draft");
  });
});
