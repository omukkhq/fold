import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/errors";
import {
  createModel,
  describeModelError,
  modelChange,
  modelSchema,
} from "./model";

const refusal = (code: string, details: Record<string, unknown> = {}) =>
  new ApiError(code, "the message must not matter", details);

describe("modelSchema", () => {
  it("trims the name and accepts an empty one", () => {
    expect(modelSchema.parse({ model: "  opus " })).toEqual({ model: "opus" });
    expect(modelSchema.parse({ model: "   " })).toEqual({ model: "" });
  });

  it("refuses a name with a space or another white space", () => {
    for (const model of ["opus 4", "opus\t4", "opus\n4"]) {
      const result = modelSchema.safeParse({ model });
      expect(result.success, model).toBe(false);
      expect(result.error?.issues[0]?.message).toBe(
        "A model name has no spaces.",
      );
    }
  });
});

describe("createModel", () => {
  it("gives the trimmed name, or nothing for an empty field", () => {
    expect(createModel(" opus ")).toBe("opus");
    expect(createModel("")).toBeUndefined();
    expect(createModel("  ")).toBeUndefined();
  });
});

describe("modelChange", () => {
  it("sets a new name", () => {
    expect(modelChange(" sonnet ", null)).toEqual({ model: "sonnet" });
    expect(modelChange("sonnet", undefined)).toEqual({ model: "sonnet" });
    expect(modelChange("sonnet", "opus")).toEqual({ model: "sonnet" });
  });

  it("clears the model when the text is empty and a model is set", () => {
    expect(modelChange("", "opus")).toEqual({ clear_model: true });
    expect(modelChange("   ", "opus")).toEqual({ clear_model: true });
  });

  it("sends nothing when the text is the model already", () => {
    expect(modelChange("opus", "opus")).toBeNull();
    expect(modelChange(" opus ", "opus")).toBeNull();
    expect(modelChange("", null)).toBeNull();
    expect(modelChange("", undefined)).toBeNull();
  });
});

describe("describeModelError", () => {
  it("names the refused model name for an invalid request without a reason", () => {
    const text = describeModelError(refusal("invalid_request"))?.text;
    expect(text).toMatch(/refused this model name/);
    expect(text).toMatch(/no hyphen at the start and at most 128 characters/);
  });

  it("keeps the text of the other task refusals", () => {
    expect(
      describeModelError(refusal("invalid_request", { reason: "two_areas" }))
        ?.text,
    ).toMatch(/one area label/);
    expect(describeModelError(refusal("task_closed"))?.text).toMatch(/closed/);
    expect(describeModelError(refusal("unknown_thing"))).toBeNull();
  });
});
