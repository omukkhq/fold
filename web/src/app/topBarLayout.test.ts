import { describe, expect, it } from "vitest";
import {
  GO_TO_ID_MIN,
  NARROW_ONLY,
  NARROW_SPACER,
  SWITCHER_FIT,
  WIDE_ONLY,
  menuAlert,
  goToIdForm,
  menuLabel,
  switcherTooltip,
} from "./topBarLayout";
import tokensCss from "../styles/tokens.css?raw";
import themeCss from "../styles/index.css?raw";

describe("the top bar layout", () => {
  it("swaps the full row and the menu at the wide breakpoint of 1440px", () => {
    expect(WIDE_ONLY).toBe("max-wide:hidden");
    expect(NARROW_ONLY).toBe("wide:hidden");
    expect(themeCss).toMatch(/--breakpoint-wide:\s*90rem;/);
  });

  it("grows a spacer below the wide breakpoint only, so the right group keeps the edge and the switcher shrinks first", () => {
    expect(NARROW_SPACER.split(" ").sort()).toEqual(
      ["flex-1", "min-w-0", NARROW_ONLY].sort(),
    );
  });
});

describe("the project switcher's tooltip", () => {
  it("names only a slug the switcher cuts", () => {
    expect(switcherTooltip("a".repeat(SWITCHER_FIT))).toBeNull();
    expect(switcherTooltip("nobs-demo")).toBeNull();
    expect(switcherTooltip("frontend-rewrite-demo")).toBe(
      "frontend-rewrite-demo",
    );
  });
});

describe("the menu button's alert", () => {
  it("says nothing while the stream is live or connecting and the agents run", () => {
    expect(menuAlert("live", false)).toBeNull();
    expect(menuAlert("connecting", false)).toBeNull();
    expect(menuLabel(null)).toBe("Menu");
  });

  it("tells a reconnecting stream before a pause", () => {
    const alert = menuAlert("reconnecting", true);
    expect(alert).toEqual({ label: "Reconnecting", dot: "bg-warn" });
    expect(menuLabel(alert)).toBe("Menu, Reconnecting");
  });

  it("tells paused agents", () => {
    const alert = menuAlert("live", true);
    expect(alert).toEqual({ label: "Agents paused", dot: "bg-warn" });
    expect(menuLabel(alert)).toBe("Menu, Agents paused");
  });
});

describe("the Go to ID control's form", () => {
  it("keeps the minimum the token holds", () => {
    expect(tokensCss).toContain(
      `--width-search-min: ${String(GO_TO_ID_MIN)}px;`,
    );
  });

  it("is the full box when the room is enough and an icon button when it is not, at the edges of the minimum", () => {
    expect(goToIdForm(GO_TO_ID_MIN)).toBe("box");
    expect(goToIdForm(GO_TO_ID_MIN + 1)).toBe("box");
    expect(goToIdForm(GO_TO_ID_MIN - 1)).toBe("icon");
    expect(goToIdForm(0)).toBe("icon");
  });

  it("is the box while the control is not measured", () => {
    expect(goToIdForm(null)).toBe("box");
  });

  it("is an icon button at 1440px with a 10-letter project name and two-digit counts", () => {
    // The old row gave the box 3px and the spacer beside it the same 3px, with a 16px gap between them. The slot that replaces both gets the three.
    const oldBox = 3;
    const oldSpacer = 3;
    const gap = 16;
    const room = oldBox + oldSpacer + gap;
    expect(room).toBeLessThan(GO_TO_ID_MIN);
    expect(goToIdForm(room)).toBe("icon");
  });
});
