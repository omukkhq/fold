import { describe, expect, it } from "vitest";
import { CHECKS_FILE_CHIP, changesChecksFile } from "./checksFile";

describe("changesChecksFile", () => {
  it("is true only when the flag is true", () => {
    expect(changesChecksFile({ changes_checks_file: true })).toBe(true);
    expect(changesChecksFile({ changes_checks_file: false })).toBe(false);
    expect(changesChecksFile({})).toBe(false);
    expect(changesChecksFile({ changes_checks_file: null })).toBe(false);
    expect(changesChecksFile(null)).toBe(false);
    expect(changesChecksFile(undefined)).toBe(false);
  });

  it("names the file in the chip", () => {
    expect(CHECKS_FILE_CHIP).toBe("Changes fold-checks.toml");
  });
});
