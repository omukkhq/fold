import { useRouterState } from "@tanstack/react-router";
import { createContext, useCallback, useContext, useMemo } from "react";
import type { TaskStatus } from "@/api/board";

/** The board and its dialogs are sibling routes. Keep their viewport only for this visit to this project's board. */
class BoardPosition {
  private readonly offsets = new Map<string, { left: number; top: number }>();
  private column: TaskStatus | null = null;

  get selected() {
    return this.column;
  }

  select(status: TaskStatus) {
    this.column = status;
  }

  attach(key: string, element: HTMLDivElement) {
    const offset = this.offsets.get(key);
    if (offset) {
      element.scrollLeft = offset.left;
      element.scrollTop = offset.top;
    }
    return () => {
      this.offsets.set(key, {
        left: element.scrollLeft,
        top: element.scrollTop,
      });
    };
  }
}

export const BoardPositionContext = createContext<BoardPosition | null>(null);

export function useBoardPosition(slug: string) {
  const project = useRouterState({
    select: ({ matches }) => {
      const route = matches.at(-1)?.routeId;
      return route === "/p/$slug/board" ||
        route === "/p/$slug/t/$task" ||
        route === "/p/$slug/t/new"
        ? slug
        : null;
    },
  });
  return useMemo(
    () => (project === null ? null : new BoardPosition()),
    [project],
  );
}

export function useBoardScroll(key: string) {
  const position = useContext(BoardPositionContext);
  return useCallback(
    (element: HTMLDivElement | null) => {
      return element ? position?.attach(key, element) : undefined;
    },
    [key, position],
  );
}
