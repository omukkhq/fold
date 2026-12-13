import type { ConnectionState } from "../live/status";

/** The top bar shows its tabs, the Agents control and the avatar from the `wide` breakpoint (1440px). With the Settings tab, two-digit counts and a slug as wide as the switcher's 128px limit, the full row measured 1430px. Below, the tabs and those controls go into the menu, and Inbox and New task stay in the bar. */
export const WIDE_ONLY = "max-wide:hidden";

export const NARROW_ONLY = "wide:hidden";

/** Below `wide` the Go to ID slot, the only item of the row that grows, is hidden, so this spacer takes the free room and keeps Inbox, New task and the menu button at the right edge. It has no minimum width, so the project switcher still shrinks first. */
export const NARROW_SPACER = `min-w-0 flex-1 ${NARROW_ONLY}`;

/** The longest slug that fits the switcher's width limit in the title face; a longer one is cut. */
export const SWITCHER_FIT = 10;

/** The switcher's tooltip, which names a slug the switcher cuts; null for a slug that fits. */
export function switcherTooltip(slug: string): string | null {
  return slug.length > SWITCHER_FIT ? slug : null;
}

/** The states inside the phone menu that a person must not miss, as a mark on the menu button and the end of its name. */
export function menuAlert(
  stream: ConnectionState,
  paused: boolean,
): { label: string; dot: string } | null {
  if (stream === "reconnecting") {
    return { label: "Reconnecting", dot: "bg-warn" };
  }
  if (paused) {
    return { label: "Agents paused", dot: "bg-warn" };
  }
  return null;
}

export function menuLabel(alert: { label: string } | null): string {
  return alert === null ? "Menu" : `Menu, ${alert.label}`;
}

/** The narrowest the Go to ID box gets, in px: the placeholder and an id such as RQ-1234 in full. The token `--width-search-min` holds the same number. */
export const GO_TO_ID_MIN = 104;

/** The Go to ID control is the full box or, when the bar has no room for the box, an icon button that opens it. */
export type GoToIdForm = "box" | "icon";

/** The form from the width in px that the bar leaves to the control; a control not measured yet or not shown (null) is the box. */
export function goToIdForm(room: number | null): GoToIdForm {
  return room === null || room >= GO_TO_ID_MIN ? "box" : "icon";
}
