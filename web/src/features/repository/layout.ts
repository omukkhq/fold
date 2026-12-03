/** The width below which the Files view shows one pane at a time, as `md` draws it. */
export const PHONE_WIDTH = "(max-width: 47.99rem)";

/** Which panes of the Files view are on the screen. */
export interface FilesPanes {
  tree: boolean;
  file: boolean;
  /** The button above the file that brings the tree back on a phone. */
  treeButton: boolean;
}

/**
 * Wide, the tree and the open file sit side by side and each scrolls on its own, so the code shows without a page scroll. On a phone one pane shows at a time: the tree until a file opens, then the file with a button that brings the tree back, as the Messages screen shows a thread or its list.
 */
export function filesPanes(
  phone: boolean,
  fileOpen: boolean,
  treeAsked: boolean,
): FilesPanes {
  if (!phone) {
    return { tree: true, file: fileOpen, treeButton: false };
  }
  if (!fileOpen) {
    return { tree: true, file: false, treeButton: false };
  }
  return treeAsked
    ? { tree: true, file: false, treeButton: false }
    : { tree: false, file: true, treeButton: true };
}
