import { describe, expect, it } from "vitest";
import {
  proposalDetail,
  proposalSummary,
  proposalVersion,
} from "@/test/proposals";
import {
  draftBody,
  heldVersion,
  keptText,
  newerVersion,
  nextPin,
  olderVersionBlock,
  pinScope,
} from "./newerVersion";
import { resolveView } from "./view";

/** P-4 with v3 current. */
const p = proposalDetail(proposalSummary("P-4", { current_version: 3 }), {
  versions: [1, 2, 3].map((n) => proposalVersion(n)),
});
const scope = pinScope("demo", "P-4");

describe("the version the Changes tab holds", () => {
  it("keeps the version shown first when a newer one becomes current (fails when the view always follows the current version)", () => {
    const first = resolveView(
      { ...p, summary: { ...p.summary, current_version: 2 } },
      {},
    );
    expect(first.version).toBe(2);
    const pin = nextPin(null, scope, "changes", {}, first);
    expect(heldVersion(pin, scope, "changes")).toBe(2);
    const later = resolveView(p, {}, heldVersion(pin, scope, "changes"));
    expect(later).toMatchObject({ version: 2, current: false });
    expect(nextPin(pin, scope, "changes", {}, later)).toBe(pin);
  });

  it("starts again at the current version for another proposal, another tab or an address that names a version", () => {
    const pin = nextPin(null, scope, "changes", {}, resolveView(p, {}, 2));
    expect(heldVersion(pin, pinScope("demo", "P-5"), "changes")).toBeNull();
    expect(heldVersion(pin, scope, "overview")).toBeNull();
    expect(nextPin(pin, scope, "overview", {}, resolveView(p, {}))).toBeNull();
    expect(
      nextPin(pin, scope, "changes", { version: 3 }, resolveView(p, {})),
    ).toBeNull();
  });

  it("falls back to the current version when the held one does not exist", () => {
    expect(resolveView(p, {}, 9).version).toBe(3);
  });

  it("names the newer version only while the address names none and the shown one is older", () => {
    expect(newerVersion(p, {}, resolveView(p, {}, 2))).toBe(3);
    expect(newerVersion(p, {}, resolveView(p, {}))).toBeNull();
    expect(
      newerVersion(p, { version: 2 }, resolveView(p, { version: 2 })),
    ).toBe(null);
  });
});

describe("olderVersionBlock", () => {
  it("says why a comment or an edit on an older version waits, with the link to the current version and the file", () => {
    const view = resolveView(p, { version: 2 });
    const comment = olderVersionBlock(p, view, "comment", "a.toml");
    expect(comment).toEqual({
      text: "This is v2. Comments go on the current version, v3.",
      link: {
        label: "Open v3",
        search: { tab: "changes", version: 3, path: "a.toml" },
      },
    });
    expect(olderVersionBlock(p, view, "edit", null)).toEqual({
      text: "This is v2. An edit goes on the current version, v3.",
      link: { label: "Open v3", search: { tab: "changes", version: 3 } },
    });
    expect(comment && keptText(comment)).toBe(
      "This is v2. Comments go on the current version, v3. Your text stays here.",
    );
  });

  it("has nothing to say on the current version", () => {
    expect(olderVersionBlock(p, resolveView(p, {}), "comment", "a")).toBeNull();
  });
});

describe("draftBody", () => {
  it("gives the typed text back only to a box on the same lines", () => {
    const draft = { key: "a.toml:new:4:4", body: "On line 4" };
    expect(draftBody(draft, "a.toml:new:4:4")).toBe("On line 4");
    expect(draftBody(draft, "a.toml:new:2:2")).toBe("");
    expect(draftBody(draft, "b.toml:new:4:4")).toBe("");
    expect(draftBody(null, "a.toml:new:4:4")).toBe("");
  });
});
