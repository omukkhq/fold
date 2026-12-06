import { useLayoutEffect, useState, type RefObject } from "react";

/** A hidden element measures 0, which is no room to decide on. */
export function shownWidth(width: number): number | null {
  return width > 0 ? width : null;
}

/** The width in px of the element, kept current while it resizes; null until measured and while the element is not shown. A browser without `ResizeObserver` never measures. */
export function useMeasuredWidth(
  element: RefObject<HTMLElement | null>,
): number | null {
  const [width, setWidth] = useState<number | null>(null);
  useLayoutEffect(() => {
    const target = element.current;
    if (target === null || typeof ResizeObserver === "undefined") {
      return;
    }
    const measure = () => {
      setWidth(shownWidth(target.getBoundingClientRect().width));
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(target);
    return () => {
      observer.disconnect();
    };
  }, [element]);
  return width;
}
