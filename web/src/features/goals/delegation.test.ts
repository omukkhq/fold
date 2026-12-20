import { describe, expect, it } from "vitest";
import type { Delegation, GoalVersion } from "@/api/goals";
import {
  STANDING,
  canGrant,
  canWithdraw,
  decisionBody,
  decisionChoices,
  delegationChanges,
  delegationFields,
  delegationTerms,
  dollars,
  expiryInput,
  expiryMillis,
  grantBody,
  microDollars,
  termLines,
} from "./delegation";
import { changedParts, fieldsOf, submission } from "./draft";

const terms: Delegation = {
  operations: ["publish", "split"],
  areas: ["web", "api"],
  kinds: ["proposal", "human"],
  models: ["opus"],
  human_review_areas: ["web"],
  allow_main_approves: false,
  limits: { max_tasks_per_revision: 5, max_revisions: 2, max_retries: 1 },
};

const time = (at: number) => `t${String(at)}`;

function version(delegation?: Delegation): GoalVersion {
  return {
    summary: {
      goal: "G-1",
      version: 1,
      outcome: "Save offline",
      owner: "human:ana",
      created_by: "human:ana",
      created_at: 0,
      review: {
        active_version: null,
        submitted_by: "human:ana",
        submitted_at: 1,
        decision: null,
        decided_by: null,
        decided_at: null,
        reason: null,
      },
    },
    draft: {
      outcome: "Save offline",
      rationale: "",
      constraints: [],
      exclusions: [],
      criteria: [],
      milestones: [],
      ...(delegation ? { delegation } : {}),
    },
    milestone_ids: {},
    planning: delegation ? "bounded" : "plan_by_plan",
    delegation: delegation
      ? {
          standing: "proposed",
          digest: "d".repeat(64),
          expires_at: null,
          granted_by: null,
          granted_at: null,
          revoked_by: null,
          revoked_at: null,
          revoke_reason: null,
        }
      : null,
  };
}

describe("delegation fields", () => {
  it("round-trips saved terms and leaves a goal without terms plan by plan", () => {
    const at = new Date(2027, 0, 2, 3, 4).getTime();
    const saved = { ...terms, expires_at: at };
    const fields = delegationFields(saved);
    expect(fields).toMatchObject({
      enabled: true,
      areas: "web, api",
      models: "opus",
      humanReviewAreas: "web",
      maxTasks: "5",
      expires: "2027-01-02T03:04",
    });
    expect(delegationTerms(fields)).toEqual({
      ...saved,
      operations: ["publish", "split"],
      kinds: ["proposal", "human"],
    });
    const none = delegationFields(null);
    expect(none.enabled).toBe(false);
    expect(none.expires).toBe("");
    expect(delegationTerms(none)).toBeNull();
    expect(delegationTerms({ ...none, enabled: true })).toEqual({
      operations: ["publish"],
      areas: [],
      kinds: ["proposal"],
      models: [],
      human_review_areas: [],
      allow_main_approves: false,
      limits: { max_tasks_per_revision: 10, max_revisions: 5, max_retries: 1 },
    });
  });

  it("orders choices, drops blank and repeated names and sends a broken limit as 0", () => {
    const fields = {
      ...delegationFields(terms),
      operations: ["retry", "publish"] as const,
      areas: " web, , api,web ",
      maxTasks: "2.5",
      maxRetries: "",
    };
    const sent = delegationTerms({
      ...fields,
      operations: [...fields.operations],
    });
    expect(sent?.operations).toEqual(["publish", "retry"]);
    expect(sent?.areas).toEqual(["web", "api"]);
    expect(sent?.limits.max_tasks_per_revision).toBe(0);
    expect(sent?.limits.max_retries).toBe(0);
  });

  it("keeps a saved expiry to the millisecond until the person changes it", () => {
    const saved = {
      ...terms,
      expires_at: new Date(2027, 0, 2, 3, 4, 5, 678).getTime(),
    };
    const fields = delegationFields(saved);
    expect(delegationTerms(fields)?.expires_at).toBe(saved.expires_at);
    const moved = delegationTerms({ ...fields, expires: "2027-01-03T03:04" });
    expect(moved?.expires_at).toBe(new Date(2027, 0, 3, 3, 4).getTime());
    expect(delegationTerms({ ...fields, expires: "" })).not.toHaveProperty(
      "expires_at",
    );
  });

  it("reads an expiry in local time and ignores an empty or broken one", () => {
    const at = new Date(2027, 5, 7, 8, 9).getTime();
    expect(expiryMillis(expiryInput(at))).toBe(at);
    expect(expiryMillis("  ")).toBeNull();
    expect(expiryMillis("not a time")).toBeNull();
  });

  it("carries the terms through a draft and names them among the changes", () => {
    const fields = fieldsOf(version(terms).draft);
    expect(fields.delegation.enabled).toBe(true);
    const body = submission(fields, 1, "ana", undefined);
    expect(body.draft.delegation).toEqual(terms);
    const plain = submission(fieldsOf(version().draft), 1, "ana", undefined);
    expect(plain.draft).not.toHaveProperty("delegation");
    expect(changedParts(version().draft, version(terms).draft)).toBe(
      "Changed: delegation.",
    );
  });
});

describe("delegation boundaries", () => {
  const bounded: Delegation = {
    ...terms,
    providers: ["openai-codex"],
    payers: ["work"],
    max_spend_micro_usd: 25_500_000,
    external_resources: ["hosted queue"],
  };

  it("round-trips the providers, payers, spending ceiling and external resources", () => {
    const fields = delegationFields(bounded);
    expect(fields).toMatchObject({
      providers: "openai-codex",
      payers: "work",
      spendCeiling: "25.50",
      externalResources: "hosted queue",
    });
    expect(delegationTerms(fields)).toEqual(bounded);
    const lines = Object.fromEntries(
      termLines(bounded, time).map((l) => [l.name, l.value]),
    );
    expect(lines).toMatchObject({
      Providers: "openai-codex",
      Payers: "work",
      "Spending ceiling": "$25.50",
      "External resources": "hosted queue",
    });
  });

  it("reads a dollar amount and sends one that is no amount as 0", () => {
    expect(microDollars("")).toBeNull();
    expect(microDollars(" $1.5 ")).toBe(1_500_000);
    expect(microDollars("-2")).toBe(0);
    expect(microDollars("ten")).toBe(0);
    expect(dollars(1_234_567)).toBe("1.23");
    const fields = { ...delegationFields(terms), spendCeiling: "ten" };
    expect(delegationTerms(fields)?.max_spend_micro_usd).toBe(0);
  });
});

describe("delegation terms", () => {
  it("lists every term with readable names", () => {
    const lines = termLines({ ...terms, expires_at: 9 }, time);
    expect(Object.fromEntries(lines.map((l) => [l.name, l.value]))).toEqual({
      Operations:
        "Publish the first plan of a milestone, Split an unstarted task",
      Areas: "web, api",
      "Task kinds": "Proposal, Human",
      Models: "opus",
      "Human review mark in": "web",
      "Main approves proposals": "Not allowed",
      Limits: "5 tasks per revision · 2 revisions · 1 retries per failure",
      Expires: "t9",
      Providers: "none",
      Payers: "none",
      "Spending ceiling": "None: any spending needs a person",
      "External resources": "none",
    });
    const bare = termLines(
      {
        operations: ["order"],
        areas: [],
        kinds: [],
        limits: terms.limits,
        allow_main_approves: true,
      },
      time,
    );
    expect(bare.find((l) => l.name === "Models")?.value).toBe("none");
    expect(bare.find((l) => l.name === "Expires")?.value).toBe("Never");
    expect(bare.find((l) => l.name === "Main approves proposals")?.value).toBe(
      "Allowed",
    );
  });

  it("compares the terms of two versions", () => {
    expect(delegationChanges(undefined, null, time)).toEqual([]);
    const added = delegationChanges(undefined, terms, time);
    expect(added[0]).toEqual({
      name: "Delegation",
      before: "Plan by plan",
      after: "Bounded planning",
    });
    expect(added[2]).toEqual({
      name: "Delegation · Areas",
      before: undefined,
      after: "web, api",
    });
    const removed = delegationChanges(terms, null, time);
    expect(removed[0]?.after).toBe("Plan by plan");
    expect(removed[1]?.after).toBeUndefined();
    expect(delegationChanges(terms, terms, time)).toEqual([]);
    expect(
      delegationChanges(terms, { ...terms, areas: ["web"] }, time),
    ).toEqual([
      { name: "Delegation · Areas", before: "web, api", after: "web" },
    ]);
  });
});

describe("delegation decisions", () => {
  const request = { request_key: "k", expected_human: "ana" };

  it("offers an explicit choice only for a version with terms", () => {
    expect(decisionChoices(version())).toEqual(["approve", "return"]);
    expect(decisionChoices(version(terms))).toEqual([
      "approve_with_delegation",
      "approve_without_delegation",
      "return",
    ]);
    const expired = version(terms);
    if (!expired.delegation) throw new Error("missing delegation");
    expired.delegation.standing = "expired";
    expect(decisionChoices(expired)).toEqual([
      "approve_without_delegation",
      "return",
    ]);
  });

  it("names the digest on screen only when granting", () => {
    expect(
      decisionBody("approve_with_delegation", version(terms), request, " "),
    ).toEqual({
      ...request,
      action: "approve_with_delegation",
      reason: null,
      delegation_digest: "d".repeat(64),
    });
    expect(
      decisionBody("approve_without_delegation", version(terms), request, "Ok"),
    ).toEqual({
      ...request,
      action: "approve_without_delegation",
      reason: "Ok",
    });
    expect(() =>
      decisionBody("approve_with_delegation", version(), request, ""),
    ).toThrow();
  });

  it("grants only proposed terms of the active version approved plan by plan", () => {
    const approved = version(terms);
    approved.summary.review = {
      ...approved.summary.review,
      active_version: 1,
      decision: "approve",
      decided_by: "human:ana",
      decided_at: 2,
    };
    expect(canGrant(approved)).toBe(true);
    expect(grantBody(approved, "ana")).toEqual({
      action: "grant",
      delegation_digest: "d".repeat(64),
      expected_human: "ana",
    });
    expect(canGrant(version(terms)), "not decided yet").toBe(false);
    const delegation = approved.delegation;
    if (!delegation) throw new Error("missing delegation");
    for (const standing of [
      "granted",
      "revoked",
      "expired",
      "superseded",
    ] as const) {
      expect(
        canGrant({ ...approved, delegation: { ...delegation, standing } }),
      ).toBe(false);
    }
    const replaced = {
      ...approved,
      summary: {
        ...approved.summary,
        review: { ...approved.summary.review, active_version: 2 },
      },
    };
    expect(canGrant(replaced), "a newer version is active").toBe(false);
    const returned = {
      ...approved,
      summary: {
        ...approved.summary,
        review: { ...approved.summary.review, decision: "return" as const },
      },
    };
    expect(canGrant(returned)).toBe(false);
    const plain = version();
    plain.summary.review = approved.summary.review;
    expect(canGrant(plain), "no terms").toBe(false);
    expect(() => grantBody(plain, "ana")).toThrow();
  });

  it("withdraws only a delegation that holds", () => {
    const proposed = version(terms);
    expect(canWithdraw(proposed)).toBe(false);
    expect(canWithdraw(version())).toBe(false);
    const delegation = proposed.delegation;
    if (!delegation) throw new Error("missing delegation");
    for (const standing of [
      "granted",
      "revoked",
      "expired",
      "superseded",
    ] as const) {
      expect(
        canWithdraw({
          ...proposed,
          delegation: { ...delegation, standing },
        }),
      ).toBe(standing === "granted");
      expect(STANDING[standing]).toMatch(/\S/);
    }
  });
});
