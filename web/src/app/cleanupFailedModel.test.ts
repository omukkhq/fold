import { describe, expect, it } from "vitest";
import {
  cleanupFolder,
  cleanupFolderLabel,
  cleanupHeadline,
  cleanupView,
} from "./cleanupFailedModel";

describe("cleanupFolder", () => {
  it("names a workspace id, the check folder, or any other folder, and none for an absent one", () => {
    expect(cleanupFolder("ws-12")).toEqual({ kind: "workspace", id: "ws-12" });
    expect(cleanupFolder("checks")).toEqual({ kind: "checks" });
    expect(cleanupFolder("elsewhere")).toEqual({
      kind: "other",
      name: "elsewhere",
    });
    expect(cleanupFolder(null)).toBeNull();
    expect(cleanupFolder(undefined)).toBeNull();
    expect(cleanupFolder("  ")).toBeNull();
  });

  it("labels each kind of folder", () => {
    expect(cleanupFolderLabel({ kind: "workspace", id: "ws-1" })).toBe(
      "Workspace",
    );
    expect(cleanupFolderLabel({ kind: "checks" })).toBe("Check folder of main");
    expect(cleanupFolderLabel({ kind: "other", name: "x" })).toBe("Folder");
  });
});

describe("cleanupHeadline", () => {
  it("says a timed-out cleanup and a failed one apart", () => {
    expect(cleanupHeadline(true)).toBe(
      "A cleanup ran out of time. Services may still run",
    );
    expect(cleanupHeadline(false)).toBe(
      "A cleanup failed. Services may still run",
    );
  });
});

describe("cleanupView", () => {
  it("reads the code, folder, log, paths and reason of the item", () => {
    expect(
      cleanupView({
        code: "workspace_cleanup_timed_out",
        folder: "ws-12",
        log: "stopping db\n",
        paths: ["fold-checks.toml"],
        reason: " Stop the services, then run `fld gc` ",
      }),
    ).toEqual({
      timedOut: true,
      folder: { kind: "workspace", id: "ws-12" },
      log: "stopping db\n",
      paths: ["fold-checks.toml"],
      reason: "Stop the services, then run `fld gc`",
    });
  });

  it("treats a failed code as not timed out", () => {
    expect(
      cleanupView({
        code: "workspace_cleanup_failed",
        folder: "checks",
        log: "x",
        paths: [],
        reason: null,
      }),
    ).toMatchObject({ timedOut: false, folder: { kind: "checks" } });
  });

  it("renders an item without the optional folder and code, and with a blank log", () => {
    expect(cleanupView({ paths: [], reason: "  ", log: " \n" })).toEqual({
      timedOut: false,
      folder: null,
      log: null,
      paths: [],
      reason: null,
    });
    expect(cleanupView({ paths: [], reason: null, log: null }).log).toBeNull();
  });
});
