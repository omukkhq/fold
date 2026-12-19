/** A pointer must rest on a card this long before its detail panel opens, so sweeping across the board opens none. */
export const OPEN_DELAY_MS = 250;
/** The grace after the pointer leaves the card, so it can cross the gap into the panel. */
export const CLOSE_DELAY_MS = 150;

export interface Timers {
  set: (run: () => void, ms: number) => number;
  clear: (id: number) => void;
}

export interface HoverPeek {
  /** A mouse or pen entered the card or its panel; touch never opens the panel. */
  pointerEnter: (pointer: string) => void;
  pointerLeave: () => void;
  /** The card's details button: it opens the panel on purpose, or closes a panel it opened. */
  toggle: () => void;
  /** The focus reached the card's title or its details button: a panel that the pointer opened closes, so Tab moves on past the card and never into a panel that would keep it. */
  focusCard: () => void;
  /** Whether the panel that shows, or showed last, opened from the details button. Only such a panel takes the focus when it opens and gives it back to the button when it closes; a panel that opens under the pointer leaves the focus where it is. */
  chosen: () => boolean;
  /** A press inside the open panel, such as Mark answered: the panel stays open after the pointer leaves, so the write's pending state and its error stay in view, until the pointer comes back or the person dismisses it. */
  press: () => void;
  /** Escape, or a press or the focus outside the card. */
  dismiss: () => void;
  /** Drops a pending timer when the card unmounts. */
  stop: () => void;
}

/**
 * When a card's detail panel shows: after the pointer rests on the card, until the pointer has left the card and its
 * panel, or after a press inside it until the person dismisses it. The details button opens it on purpose, and then it
 * stays until the person closes it. Keyboard focus alone never opens it, so Tab moves from card to card.
 */
export function hoverPeek(
  onChange: (open: boolean) => void,
  timers: Timers,
): HoverPeek {
  let open = false;
  let held = false;
  let chosen = false;
  let timer: number | null = null;

  const cancel = () => {
    if (timer !== null) {
      timers.clear(timer);
      timer = null;
    }
  };
  const show = (next: boolean) => {
    cancel();
    if (open !== next) {
      open = next;
      onChange(next);
    }
  };
  const later = (next: boolean, ms: number) => {
    cancel();
    timer = timers.set(() => {
      timer = null;
      if (next) {
        chosen = false;
      }
      show(next);
    }, ms);
  };
  const dismiss = () => {
    held = false;
    show(false);
  };

  return {
    pointerEnter: (pointer) => {
      if (pointer === "touch") {
        return;
      }
      if (open && chosen) {
        return;
      }
      held = false;
      if (open) {
        cancel();
      } else {
        later(true, OPEN_DELAY_MS);
      }
    },
    pointerLeave: () => {
      if (held) {
        return;
      }
      if (open) {
        later(false, CLOSE_DELAY_MS);
      } else {
        cancel();
      }
    },
    toggle: () => {
      if (open && chosen) {
        dismiss();
        return;
      }
      chosen = true;
      held = true;
      show(true);
    },
    focusCard: () => {
      if (open && !chosen) {
        dismiss();
      }
    },
    chosen: () => chosen,
    press: () => {
      if (open) {
        held = true;
      }
    },
    dismiss,
    stop: cancel,
  };
}

/**
 * The panel stays inside the scrolling board area, never over the top bar: its bounds are the page's `main`, whose
 * height also gives the panel its most height. A card outside a `main`, as in a test, takes the window.
 */
export function panelBoundary<T>(card: {
  closest: (selector: string) => T | null;
}): T | null {
  return card.closest("main");
}
