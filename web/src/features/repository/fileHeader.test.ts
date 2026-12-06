import { describe, expect, it } from "vitest";
import { breadcrumb, fileFacts } from "./fileHeader";

describe("breadcrumb", () => {
  it("splits a path into its folders, each with the path up to it, and its name", () => {
    expect(breadcrumb("web/src/board.ts")).toEqual({
      folders: [
        { name: "web", path: "web" },
        { name: "src", path: "web/src" },
      ],
      name: "board.ts",
    });
  });

  it("gives a file at the root no folders", () => {
    expect(breadcrumb("README.md")).toEqual({ folders: [], name: "README.md" });
  });

  it("keeps a non-ASCII name", () => {
    expect(breadcrumb("docs/résumé.md").name).toBe("résumé.md");
  });
});

describe("fileFacts", () => {
  it("gives a text file its line count and size", () => {
    expect(fileFacts("text", 4, 2)).toBe("2 lines · 4 B");
    expect(fileFacts("text", 1, 1)).toBe("1 line · 1 B");
    expect(fileFacts("text", 0, 0)).toBe("0 lines · 0 B");
    expect(fileFacts("text", 2048, 12_345)).toBe("12,345 lines · 2.0 KB");
  });

  it("gives any other file only its size", () => {
    expect(fileFacts("binary", 18_432, 0)).toBe("18.0 KB");
    expect(fileFacts("too_large", 5_000_000, 0)).toBe("4.8 MB");
    expect(fileFacts("symlink", 4, 0)).toBe("4 B");
  });
});
