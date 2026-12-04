import { describe, expect, it } from "vitest";
import { pinKey, pinnedKey } from "./pin";

describe("pinKey", () => {
  it("pins what the screen showed, and returns the same pin while it stays", () => {
    expect(pinKey(null, "s", null)).toBeNull();
    const pin = pinKey(null, "s", "a");
    expect(pin).toEqual({ scope: "s", key: "a" });
    expect(pinKey(pin, "s", "a")).toBe(pin);
    expect(pinKey(pin, "s", "b")).toEqual({ scope: "s", key: "b" });
    expect(pinKey(pin, "other", "a")).toEqual({ scope: "other", key: "a" });
  });

  it("drops the pin when the screen shows nothing to pin", () => {
    expect(pinKey({ scope: "s", key: "a" }, "s", null)).toBeNull();
  });
});

describe("pinnedKey", () => {
  it("reads the pin only in its own scope", () => {
    const pin = pinKey(null, "s", "a");
    expect(pinnedKey(pin, "s")).toBe("a");
    expect(pinnedKey(pin, "other")).toBeNull();
    expect(pinnedKey(null, "s")).toBeNull();
  });
});
