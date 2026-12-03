import { parseId } from "@/format/ids";
import { idHref } from "@/routes/paths";

/** What the "Go to id" box does with its text. */
export type GoToResult =
  | { kind: "empty" }
  | { kind: "open"; href: string }
  | { kind: "invalid"; message: string };

export const GO_TO_INVALID = "Not an id. Try T-12, r17 or ws-9.";

/** The page of the id in `input`, which may have spaces around it and one `#` before it. Any other text is invalid: the box never guesses. */
export function resolveGoTo(input: string, slug: string): GoToResult {
  const trimmed = input.trim();
  if (trimmed === "") {
    return { kind: "empty" };
  }
  const id = parseId(trimmed.startsWith("#") ? trimmed.slice(1) : trimmed);
  if (id === null) {
    return { kind: "invalid", message: GO_TO_INVALID };
  }
  return { kind: "open", href: idHref(slug, id.kind, id.text) };
}
