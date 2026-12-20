import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  CLOSE_DELAY_MS,
  OPEN_DELAY_MS,
  hoverPeek,
  panelBoundary,
} from "./hoverPeek";

function setup() {
  const changes: boolean[] = [];
  const peek = hoverPeek(
    (open) => {
      changes.push(open);
    },
    {
      set: (run, ms) => Number(setTimeout(run, ms)),
      clear: (id) => {
        clearTimeout(id);
      },
    },
  );
  return { peek, changes };
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("hoverPeek", () => {
  it("opens once the pointer rests on the card, and not when it only passes", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS - 1);
    peek.pointerLeave();
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([]);
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([true]);
  });

  it("keeps the panel while the pointer crosses into it, and closes after the grace", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("pen");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS - 1);
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true]);
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true, false]);
  });

  it("never opens for touch", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("touch");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([]);
  });

  it("never opens on its own for the keyboard: the details button opens it, and closes what it opened", () => {
    const { peek, changes } = setup();
    peek.toggle();
    expect(changes).toEqual([true]);
    expect(peek.chosen()).toBe(true);
    peek.toggle();
    expect(changes).toEqual([true, false]);
    // A dismiss keeps how the panel opened, so its close still gives the focus back to the button.
    peek.toggle();
    peek.dismiss();
    expect(changes).toEqual([true, false, true, false]);
    expect(peek.chosen()).toBe(true);
  });

  it("keeps a panel the button opened while the pointer comes and goes", () => {
    const { peek, changes } = setup();
    peek.toggle();
    peek.pointerEnter("mouse");
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS + OPEN_DELAY_MS);
    expect(changes).toEqual([true]);
    peek.dismiss();
    expect(changes).toEqual([true, false]);
  });

  it("takes over a panel the pointer opened when the button is pressed, and a later hover opens one that is not chosen", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(peek.chosen()).toBe(false);
    peek.toggle();
    expect(peek.chosen()).toBe(true);
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true]);
    peek.toggle();
    expect(changes).toEqual([true, false]);
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([true, false, true]);
    expect(peek.chosen()).toBe(false);
  });

  it("closes a panel the pointer opened when the focus reaches the card, and keeps one the button opened", () => {
    const { peek, changes } = setup();
    peek.focusCard();
    expect(changes).toEqual([]);
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    peek.press();
    peek.focusCard();
    expect(changes).toEqual([true, false]);
    peek.toggle();
    peek.focusCard();
    expect(changes).toEqual([true, false, true]);
  });

  it("opens from the button while a close under the pointer waits", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    peek.pointerLeave();
    peek.toggle();
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true]);
    expect(peek.chosen()).toBe(true);
  });

  it("holds the panel after a press inside it until the pointer comes back and leaves, or a dismiss", () => {
    const { peek, changes } = setup();
    peek.press();
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    peek.press();
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true]);
    peek.pointerEnter("mouse");
    peek.pointerLeave();
    vi.advanceTimersByTime(CLOSE_DELAY_MS);
    expect(changes).toEqual([true, false]);
    peek.pointerEnter("mouse");
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    peek.press();
    peek.pointerLeave();
    peek.dismiss();
    expect(changes).toEqual([true, false, true, false]);
    peek.pointerEnter("mouse");
    peek.pointerLeave();
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([true, false, true, false]);
  });

  it("drops a pending open when stopped", () => {
    const { peek, changes } = setup();
    peek.pointerEnter("mouse");
    peek.stop();
    vi.advanceTimersByTime(OPEN_DELAY_MS);
    expect(changes).toEqual([]);
    peek.stop();
  });
});

describe("panelBoundary", () => {
  it("keeps the panel inside the page's main area, below the top bar", () => {
    const main = { tagName: "MAIN" };
    const asked: string[] = [];
    const card = {
      closest: (selector: string) => {
        asked.push(selector);
        return main;
      },
    };
    expect(panelBoundary(card)).toBe(main);
    expect(asked).toEqual(["main"]);
  });

  it("takes the window for a card outside a main area", () => {
    expect(panelBoundary({ closest: () => null })).toBeNull();
  });
});
