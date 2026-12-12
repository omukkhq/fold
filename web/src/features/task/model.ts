import { apiErrorCode, apiErrorReason } from "@/api/errors";
import { z } from "zod";
import { describeError, type ErrorView } from "./errors";

export const MODEL_HINT =
  "A Claude Code model name without spaces, such as opus. Leave it empty to follow the area, the role and the default.";

const NO_SPACES = "A model name has no spaces.";

/** The model field as a person types it. An empty value means no model, so it is valid; the daemon checks the name itself. */
export const modelField = z
  .string()
  .trim()
  .refine((value) => !/\s/u.test(value), NO_SPACES);

export const modelSchema = z.object({ model: modelField });
export type ModelForm = z.infer<typeof modelSchema>;

/** The `model` of a create request: the trimmed name, or undefined so the body leaves the key out. */
export function createModel(raw: string): string | undefined {
  const name = raw.trim();
  return name === "" ? undefined : name;
}

/** The part of an update body that sets or clears the model; never both keys. */
export type ModelChange = { model: string } | { clear_model: true };

/**
 * What an edit sends for the typed text against the task's current model: null when nothing changes, a `clear_model`
 * when the text is empty and a model is set, else the trimmed name.
 */
export function modelChange(
  raw: string,
  current: string | null | undefined,
): ModelChange | null {
  const name = raw.trim();
  const now = current ?? "";
  if (name === now) {
    return null;
  }
  return name === "" ? { clear_model: true } : { model: name };
}

/**
 * How a refused model write is shown, by the error's `code`: the daemon refuses a name that is empty, longer than 128
 * bytes, starts with a hyphen or holds white space or a control character with `invalid_request` and no reason. Every
 * other refusal keeps the task writes' own text.
 */
export function describeModelError(error: unknown): ErrorView | null {
  if (apiErrorCode(error) === "invalid_request" && !apiErrorReason(error)) {
    return {
      field: null,
      text: "The daemon refused this model name. Write a Claude Code model name or alias, such as opus: no spaces, no hyphen at the start and at most 128 characters.",
    };
  }
  return describeError(error);
}
