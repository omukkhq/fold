import type { FileState } from "./describe";
import { formatSize } from "./describe";

/** The folders of a path and its name, as the file header draws them; each folder part keeps the path up to it. */
export interface Breadcrumb {
  folders: { name: string; path: string }[];
  name: string;
}

export function breadcrumb(path: string): Breadcrumb {
  const cut = path.lastIndexOf("/");
  const parts = cut < 0 ? [] : path.slice(0, cut).split("/");
  return {
    folders: parts.map((part, i) => ({
      name: part,
      path: parts.slice(0, i + 1).join("/"),
    })),
    name: path.slice(cut + 1),
  };
}

function linesText(count: number): string {
  return count === 1 ? "1 line" : `${count.toLocaleString("en-US")} lines`;
}

/** `128 lines · 4.1 KB` beside the path: a text file gives its line count and size, any other file only its size. `lines` is the count of the rows the view draws. */
export function fileFacts(
  kind: FileState["kind"],
  size: number,
  lines: number,
): string {
  return kind === "text"
    ? `${linesText(lines)} · ${formatSize(size)}`
    : formatSize(size);
}
