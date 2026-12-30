import {
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useRef,
  useState,
} from "react";

import { type TabsOverflow, tabsOverflow } from "../tabsScroll";

/** A pointer has to travel this far before a press becomes a drag. */
const DRAG_THRESHOLD = 4;

/**
 * The board's sideways scroll, made visible and reachable.
 *
 * The canvas is as wide as the graph, which is wider than the window more
 * often than not — and always on a phone. A box that merely clips it looks
 * finished: with overlay scrollbars nothing says there is more. So the board
 * reports which edges have plates beyond them (`overflow`, the same reading
 * the tab list uses), and can be moved three ways: scrolled, dragged with a
 * mouse, or — it is focusable — with the arrow keys.
 *
 * A drag that started on a plate must not open it: once the pointer has
 * travelled {@link DRAG_THRESHOLD} the press is a pan, and the click that
 * ends it is swallowed.
 */
export function useBoardScroll(width: number) {
  const [board, setBoard] = useState<HTMLDivElement | null>(null);
  const [overflow, setOverflow] = useState<TabsOverflow>("none");
  const drag = useRef<{ x: number; left: number; moved: boolean } | null>(null);
  const [panning, setPanning] = useState(false);

  useEffect(() => {
    if (board === null) return undefined;
    const read = () => {
      setOverflow(tabsOverflow(board.scrollLeft, board.clientWidth, board.scrollWidth));
    };
    read();
    board.addEventListener("scroll", read, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(read);
    observer?.observe(board);
    return () => {
      board.removeEventListener("scroll", read);
      observer?.disconnect();
    };
    // The canvas's width is what changes when a new layout lands.
  }, [board, width]);

  const handlers = {
    onPointerDown: (event: ReactPointerEvent<HTMLDivElement>) => {
      // Touch scrolls the box natively; a drag is for a mouse or a pen.
      if (event.pointerType === "touch" || event.button !== 0 || overflow === "none") return;
      drag.current = { x: event.clientX, left: event.currentTarget.scrollLeft, moved: false };
    },
    onPointerMove: (event: ReactPointerEvent<HTMLDivElement>) => {
      const start = drag.current;
      if (start === null) return;
      if ((event.buttons & 1) === 0) {
        drag.current = null;
        setPanning(false);
        return;
      }
      const dx = event.clientX - start.x;
      if (!start.moved && Math.abs(dx) < DRAG_THRESHOLD) return;
      start.moved = true;
      setPanning(true);
      event.currentTarget.scrollLeft = start.left - dx;
    },
    onPointerUp: () => {
      // Kept until the click that follows, which reads `moved`.
      setPanning(false);
    },
    onClickCapture: (event: ReactMouseEvent<HTMLDivElement>) => {
      const moved = drag.current?.moved === true;
      drag.current = null;
      if (moved) {
        event.preventDefault();
        event.stopPropagation();
      }
    },
  };

  return { setBoard, overflow, panning, handlers };
}
