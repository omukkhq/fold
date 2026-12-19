import { describe, expect, it } from "vitest";
import {
  NAV_ENTRIES,
  activeNav,
  navPath,
  projectHome,
  switchProjectPath,
} from "./nav";

describe("NAV_ENTRIES", () => {
  it("lists the entries in top bar order", () => {
    expect(NAV_ENTRIES.map((e) => e.label)).toEqual([
      "Board",
      "Goals",
      "Proposals",
      "Requests",
      "Messages",
      "Agents",
      "Checks",
      "Repository",
      "Activity",
      "Settings",
    ]);
  });
});

describe("navPath", () => {
  it("builds the project path of an entry", () => {
    const entry = NAV_ENTRIES.find((e) => e.id === "goals");
    expect(entry && navPath("demo", entry)).toBe("/p/demo/goals");
  });
});

describe("activeNav", () => {
  it.each([
    ["/p/demo/board", "board"],
    ["/p/demo/board/", "board"],
    ["/p/demo/t/T-12", "board"],
    ["/p/demo/plans/billing-v2", "board"],
    ["/p/demo/goals/G-7", "goals"],
    ["/p/demo/milestones/MS-2", "goals"],
    ["/p/demo/plan-reviews", "goals"],
    ["/p/demo/plan-reviews/queue/3", "goals"],
    ["/p/demo/activity", "activity"],
    ["/p/demo/proposals", "proposals"],
    ["/p/demo/proposals/P-3", "proposals"],
    ["/p/demo/batches/rb-3", "proposals"],
    ["/p/demo/knowledge", "requests"],
    ["/p/demo/requests", "requests"],
    ["/p/demo/requests/RQ-4", "requests"],
    ["/p/demo/agents", "agents"],
    ["/p/demo/messages", "messages"],
    ["/p/demo/checks", "checks"],
    ["/p/demo/runs/cr-5", "checks"],
    ["/p/demo/repository", "repository"],
    ["/p/demo/settings", "settings"],
  ])("%s selects %s", (path, id) => {
    expect(activeNav(path)).toBe(id);
  });

  it.each([
    "/",
    "/projects",
    "/sign-in",
    "/p/demo",
    "/p/demo/",
    "/p/demo/diff",
    "/p/demo/nope",
  ])("%s selects nothing", (path) => {
    expect(activeNav(path)).toBeNull();
  });
});

describe("switchProjectPath", () => {
  it.each([
    ["/p/demo/proposals/P-3", "/p/ledger/proposals"],
    ["/p/demo/goals/G-7", "/p/ledger/goals"],
    ["/p/demo/milestones/MS-2", "/p/ledger/goals"],
    ["/p/demo/requests/RQ-4", "/p/ledger/requests"],
    ["/p/demo/t/T-12", "/p/ledger/board"],
    ["/p/demo/plans/billing-v2", "/p/ledger/board"],
    ["/p/demo/batches/rb-3", "/p/ledger/proposals"],
    ["/p/demo/runs/cr-5", "/p/ledger/checks"],
    ["/p/demo/board", "/p/ledger/board"],
    ["/p/demo/diff", "/p/ledger"],
    ["/p/demo", "/p/ledger"],
  ])("%s goes to %s", (path, target) => {
    expect(switchProjectPath(path, "ledger")).toBe(target);
  });
});

describe("projectHome", () => {
  const goal = (active_version: number | null) => ({
    review: { active_version },
  });

  it("opens the board of a project without goals", () => {
    expect(projectHome([])).toBe("board");
  });

  it("opens the board while no goal has an approved version", () => {
    expect(projectHome([goal(null), goal(null)])).toBe("board");
  });

  it("opens Goals once any goal has an approved version", () => {
    expect(projectHome([goal(null), goal(2)])).toBe("goals");
  });
});
