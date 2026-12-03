import { describe, expect, it } from "vitest";
import { filesPanes } from "./layout";

describe("filesPanes", () => {
  it("shows the tree and the open file side by side on a wide screen", () => {
    expect(filesPanes(false, true, false)).toEqual({
      tree: true,
      file: true,
      treeButton: false,
    });
    expect(filesPanes(false, false, false)).toEqual({
      tree: true,
      file: false,
      treeButton: false,
    });
  });

  it("keeps both panes wide even when the tree was asked for on a phone", () => {
    expect(filesPanes(false, true, true).file).toBe(true);
  });

  it("gives a phone the tree until a file opens, then the file with a button back to the tree", () => {
    expect(filesPanes(true, false, false)).toEqual({
      tree: true,
      file: false,
      treeButton: false,
    });
    expect(filesPanes(true, true, false)).toEqual({
      tree: false,
      file: true,
      treeButton: true,
    });
    expect(filesPanes(true, true, true)).toEqual({
      tree: true,
      file: false,
      treeButton: false,
    });
  });
});
