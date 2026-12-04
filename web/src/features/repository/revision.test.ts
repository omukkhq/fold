import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import type { Revision } from "@/api/repository";
import {
  isMissingRevision,
  newerRevision,
  pickRevision,
  revisionHref,
} from "./revision";

const listed = [{ id: "r8" }, { id: "r7" }] as Revision[];

describe("pickRevision", () => {
  it("shows the newest revision when the address names none", () => {
    expect(pickRevision(listed, undefined)).toEqual({ kind: "newest" });
  });

  it("shows a listed revision from the listing", () => {
    expect(pickRevision(listed, "r7")).toEqual({ kind: "listed", id: "r7" });
  });

  it("reads a revision the listing did not reach on its own", () => {
    expect(pickRevision(listed, "r2")).toEqual({ kind: "unlisted", id: "r2" });
  });
});

describe("pickRevision with a held revision", () => {
  it("keeps the held revision, not the newest, while the address names none", () => {
    const grown = [{ id: "r9" }, ...listed] as Revision[];
    expect(pickRevision(grown, undefined, "r8")).toEqual({
      kind: "listed",
      id: "r8",
    });
    expect(pickRevision(grown, undefined, null)).toEqual({ kind: "newest" });
  });

  it("reads a held revision that the listing no longer reaches on its own", () => {
    expect(pickRevision(listed, undefined, "r2")).toEqual({
      kind: "unlisted",
      id: "r2",
    });
  });

  it("lets the address win over the held revision", () => {
    expect(pickRevision(listed, "r7", "r8")).toEqual({
      kind: "listed",
      id: "r7",
    });
  });
});

describe("newerRevision", () => {
  it("names the newest revision only when the screen holds an older one by default", () => {
    expect(newerRevision(undefined, "r8", "r9")).toBe("r9");
    expect(newerRevision(undefined, "r9", "r9")).toBeNull();
    expect(newerRevision("r8", "r8", "r9")).toBeNull();
  });
});

describe("revisionHref", () => {
  it("opens the revision in the view that is open", () => {
    expect(revisionHref("demo", "r9", "files")).toBe(
      "/p/demo/repository?revision=r9",
    );
    expect(revisionHref("demo", "r9", "history")).toBe(
      "/p/demo/repository?revision=r9&view=history",
    );
  });
});

describe("isMissingRevision", () => {
  it("reads an unknown and a malformed revision as missing, and nothing else", () => {
    expect(isMissingRevision(new ApiError("revision_not_found", ""))).toBe(
      true,
    );
    expect(isMissingRevision(new ApiError("invalid_id", ""))).toBe(true);
    expect(isMissingRevision(new ApiError("project_unavailable", ""))).toBe(
      false,
    );
    expect(isMissingRevision(new Error("offline"))).toBe(false);
  });
});
