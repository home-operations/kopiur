/**
 * Where a popover goes so that all of it is on screen — the arithmetic,
 * apart from the component, so it can be tested without a layout engine
 * (jsdom has none).
 */

/** Space between the trigger and the panel, as in the stylesheet. */
export const POPOVER_GAP = 6;

/** The closest a panel comes to an edge of the viewport. */
export const POPOVER_MARGIN = 8;

/** The least height a panel is squeezed to before it scrolls inside itself. */
const MIN_HEIGHT = 96;

export type PopoverSide = "bottom" | "top";
export type PopoverAlign = "start" | "end";

/** A box's edges in viewport pixels — a `DOMRect`, or as much of one as is read. */
export interface Edges {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export interface FixedPlace {
  /** The side it ended up on: the one asked for, unless only the other has room. */
  side: PopoverSide;
  top?: number;
  bottom?: number;
  left?: number;
  right?: number;
  /** Set only when the panel is taller than the room on its side; it then scrolls. */
  maxHeight?: number;
}

/**
 * Place a panel pinned to the screen (`strategy="fixed"`) against its
 * trigger.
 *
 * Vertically it opens on the side asked for when it fits there, on the other
 * side when it fits only there, and otherwise on whichever has more room,
 * capped to that room. Horizontally it lines up with the trigger's start or
 * end edge and is then slid back inside the viewport, so a trigger near an
 * edge never hangs its panel off the screen.
 */
export function placeFixed({
  trigger,
  panel,
  viewport,
  side,
  align,
}: {
  trigger: Edges;
  panel: { width: number; height: number };
  viewport: { width: number; height: number };
  side: PopoverSide;
  align: PopoverAlign;
}): FixedPlace {
  const room: Record<PopoverSide, number> = {
    bottom: viewport.height - trigger.bottom - POPOVER_GAP - POPOVER_MARGIN,
    top: trigger.top - POPOVER_GAP - POPOVER_MARGIN,
  };
  const other: PopoverSide = side === "bottom" ? "top" : "bottom";
  const chosen: PopoverSide =
    panel.height <= room[side]
      ? side
      : panel.height <= room[other] || room[other] > room[side]
        ? other
        : side;

  const place: FixedPlace = { side: chosen };
  if (chosen === "bottom") {
    place.top = trigger.bottom + POPOVER_GAP;
  } else {
    place.bottom = viewport.height - trigger.top + POPOVER_GAP;
  }
  if (panel.height > room[chosen]) {
    place.maxHeight = Math.max(room[chosen], MIN_HEIGHT);
  }

  // The furthest a start edge may sit and still leave the whole panel on
  // screen; a panel wider than the screen starts at the margin.
  const lastStart = Math.max(POPOVER_MARGIN, viewport.width - POPOVER_MARGIN - panel.width);
  if (align === "start") {
    place.left = Math.min(Math.max(trigger.left, POPOVER_MARGIN), lastStart);
  } else {
    // `right` is measured from the viewport's right edge.
    const lastEnd = Math.max(POPOVER_MARGIN, viewport.width - POPOVER_MARGIN - panel.width);
    place.right = Math.min(Math.max(viewport.width - trigger.right, POPOVER_MARGIN), lastEnd);
  }
  return place;
}

/**
 * How far to slide a panel that hangs in the page's flow (`strategy=
 * "absolute"`) so that it is inside the viewport: negative moves it left.
 * `0` when it already is. A panel wider than the screen keeps its start in
 * view, since that is where its content begins.
 */
export function shiftIntoView(
  panel: { left: number; right: number },
  viewportWidth: number,
): number {
  if (panel.left < POPOVER_MARGIN) {
    return POPOVER_MARGIN - panel.left;
  }
  const overhang = panel.right - (viewportWidth - POPOVER_MARGIN);
  if (overhang <= 0) {
    return 0;
  }
  // Never so far that the start edge leaves the screen.
  return -Math.min(overhang, panel.left - POPOVER_MARGIN);
}
