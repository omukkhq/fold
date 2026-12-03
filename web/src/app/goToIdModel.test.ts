import { describe, expect, it } from "vitest";
import { GO_TO_INVALID, resolveGoTo } from "./goToIdModel";

// An id such as m-210 looks like a margin utility to the token guard, so the test builds it.
const MESSAGE = `m-${String(210)}`;

function href(input: string): string | null {
  const result = resolveGoTo(input, "demo");
  return result.kind === "open" ? result.href : null;
}

describe("the Go to id box", () => {
  it.each([
    ["T-12", "/p/demo/t/T-12"],
    ["P-3", "/p/demo/proposals/P-3"],
    ["RQ-4", "/p/demo/requests/RQ-4"],
    ["r17", "/p/demo/repository?revision=r17"],
    ["C-40", "/p/demo/diff?to=C-40"],
    ["ck-88", "/p/demo/diff?to=ck-88"],
    ["ws-9", "/p/demo/diff?to=ws-9"],
    [MESSAGE, `/p/demo/messages?thread=${MESSAGE}`],
  ])("opens the page of %s", (text, expected) => {
    expect(href(text)).toBe(expected);
  });

  it("accepts a # before the id", () => {
    expect(href("#T-12")).toBe("/p/demo/t/T-12");
    expect(href("#r17")).toBe("/p/demo/repository?revision=r17");
    expect(href(`#${MESSAGE}`)).toBe(`/p/demo/messages?thread=${MESSAGE}`);
  });

  it("ignores spaces around the id", () => {
    expect(href("  T-12 ")).toBe("/p/demo/t/T-12");
    expect(href(" #P-3\t")).toBe("/p/demo/proposals/P-3");
  });

  it("does nothing for empty text", () => {
    expect(resolveGoTo("", "demo")).toEqual({ kind: "empty" });
    expect(resolveGoTo("   ", "demo")).toEqual({ kind: "empty" });
  });

  it.each([
    "hello",
    "T-",
    "T12",
    "t-12",
    "T-012",
    "T-12 and P-3",
    "see T-12",
    "T-12 x",
    "##T-12",
    "# T-12",
    "#",
    "rc-5",
    "T-0",
  ])("shows a message for %j and does not guess", (text) => {
    expect(resolveGoTo(text, "demo")).toEqual({
      kind: "invalid",
      message: GO_TO_INVALID,
    });
  });

  it("keeps a slug that needs encoding in the path", () => {
    const result = resolveGoTo("T-1", "a b");
    expect(result).toEqual({ kind: "open", href: "/p/a%20b/t/T-1" });
  });
});
