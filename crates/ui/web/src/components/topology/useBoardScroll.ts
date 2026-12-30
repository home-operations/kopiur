import {
  type DragEvent as ReactDragEvent,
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
 * A drag that started on a plate must not open it, or carry its link off:
 * once the pointer has travelled {@link DRAG_THRESHOLD} the press is a pan,
 * the board captures the pointer, and the one click that ends the pan is
 * swallowed — that click only. A pan that is cancelled, or released where no
 * click follows, leaves nothing behind to swallow a later one.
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

  // Whether the click that ends a pan is still to come. Set at the release
  // and cleared by that click — or, when none comes (the release landed on
  // nothing clickable, or outside), by the tick after it. Left set, it would
  // swallow the next click however much later it came: an Enter on a plate.
  const swallow = useRef(false);
  const swallowTimer = useRef<number | undefined>(undefined);
  useEffect(
    () => () => {
      window.clearTimeout(swallowTimer.current);
    },
    [],
  );
  /** The pan is over, however it ended; nothing of it outlives this. */
  const forget = () => {
    drag.current = null;
    setPanning(false);
  };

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
        forget();
        return;
      }
      const dx = event.clientX - start.x;
      if (!start.moved && Math.abs(dx) < DRAG_THRESHOLD) return;
      if (!start.moved) {
        start.moved = true;
        setPanning(true);
        // From here the pointer is the board's: the pan goes on over a plate
        // and past the board's edge, and its release is heard wherever it is.
        event.currentTarget.setPointerCapture(event.pointerId);
      }
      event.currentTarget.scrollLeft = start.left - dx;
    },
    onPointerUp: () => {
      const moved = drag.current?.moved === true;
      forget();
      if (!moved) return;
      swallow.current = true;
      window.clearTimeout(swallowTimer.current);
      swallowTimer.current = window.setTimeout(() => {
        swallow.current = false;
      }, 0);
    },
    // Cancelled (the browser took the gesture) or released somewhere the
    // board never hears a click from: no click is owed, so none is swallowed.
    onPointerCancel: forget,
    onLostPointerCapture: forget,
    // A plate is a link, and a link dragged is a link carried off the page.
    onDragStart: (event: ReactDragEvent<HTMLDivElement>) => {
      event.preventDefault();
    },
    onClickCapture: (event: ReactMouseEvent<HTMLDivElement>) => {
      if (!swallow.current) return;
      swallow.current = false;
      event.preventDefault();
      event.stopPropagation();
    },
  };

  return { setBoard, overflow, panning, handlers };
}
