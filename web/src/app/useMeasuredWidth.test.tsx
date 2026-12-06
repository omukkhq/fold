// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { shownWidth, useMeasuredWidth } from "./useMeasuredWidth";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

let widthNow = 0;
let observers: FakeObserver[] = [];

class FakeObserver {
  disconnected = false;
  constructor(private readonly run: () => void) {
    observers.push(this);
  }
  observe() {}
  disconnect() {
    this.disconnected = true;
  }
  fire() {
    this.run();
  }
}

function Probe() {
  const ref = useRef<HTMLDivElement>(null);
  const width = useMeasuredWidth(ref);
  return (
    <div ref={ref} data-testid="probe">
      {width === null ? "unmeasured" : String(width)}
    </div>
  );
}

function install(): void {
  observers = [];
  vi.stubGlobal("ResizeObserver", FakeObserver);
  vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(() =>
    DOMRect.fromRect({ width: widthNow }),
  );
}

function Detached() {
  const ref = useRef<HTMLDivElement>(null);
  const width = useMeasuredWidth(ref);
  return <div>{width === null ? "unmeasured" : String(width)}</div>;
}

describe("shownWidth", () => {
  it("takes a width of 0 for an element that is not shown", () => {
    expect(shownWidth(0)).toBeNull();
    expect(shownWidth(0.5)).toBe(0.5);
  });
});

describe("useMeasuredWidth", () => {
  it("reads the width at once and again at each resize, and stops observing on unmount", () => {
    install();
    widthNow = 120;
    const { unmount } = render(<Probe />);
    expect(screen.getByTestId("probe").textContent).toBe("120");
    widthNow = 40;
    act(() => {
      observers[0]?.fire();
    });
    expect(screen.getByTestId("probe").textContent).toBe("40");
    widthNow = 0;
    act(() => {
      observers[0]?.fire();
    });
    expect(screen.getByTestId("probe").textContent).toBe("unmeasured");
    unmount();
    expect(observers[0]?.disconnected).toBe(true);
  });

  it("stays unmeasured in a browser without ResizeObserver", () => {
    vi.stubGlobal("ResizeObserver", undefined);
    render(<Probe />);
    expect(screen.getByTestId("probe").textContent).toBe("unmeasured");
  });

  it("stays unmeasured while the ref holds no element", () => {
    install();
    render(<Detached />);
    expect(observers).toHaveLength(0);
  });
});
