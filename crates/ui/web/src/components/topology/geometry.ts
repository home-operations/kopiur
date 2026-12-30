/**
 * Turning ELK's polylines into the two things the board draws: a path and a
 * point to hang a label on. Pure, so the board's geometry is a unit test
 * rather than something only a browser can show.
 */

import type { ElkPoint } from "elkjs/lib/elk-api";

import type { NodeBox } from "./elk";

/** The `d` of an orthogonal polyline: move to the first point, line to the rest. */
export function polylinePath(points: readonly ElkPoint[]): string {
  const [first, ...rest] = points;
  if (first === undefined) {
    return "";
  }
  const move = `M ${first.x} ${first.y}`;
  return rest.reduce((path, point) => `${path} L ${point.x} ${point.y}`, move);
}

/** How far a label stands off the line it names. */
const LABEL_GAP = 6;
/** A label's line box: the mono face at `--text-xs`. */
const LABEL_HEIGHT = 14;
/** Air kept between a label and anything it must not touch. */
const LABEL_CLEARANCE = 3;

/** Where an edge's label is drawn: the `<text>`'s origin and how it is anchored to it. */
export interface LabelPlace {
  x: number;
  y: number;
  anchor: "middle" | "start";
}

interface Rect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/**
 * Where an edge's label sits: beside the *longest* segment where the words
 * touch nothing — or nowhere, when there is no such segment.
 *
 * The words never sit on a line. Over a horizontal run they are centred above
 * it; beside a vertical run they start to its right — centred on a vertical
 * line the label was struck through by the very line it named. And they are
 * placed against the whole board, not just this edge: a plate behind them, or
 * any other edge's line through them, rules the segment out. A cron expression
 * half-under a plate or crossed by a line is worse than none, because the
 * reader cannot tell what they are missing; a label that cannot be read is not
 * drawn, and the same fact is in the drawer and in the spoken edge list.
 *
 * The longest clear segment is chosen because on a layered orthogonal route
 * that is the free run between two layers — the piece the eye reads as "this
 * line". A horizontal run shorter than the words is passed over: a label
 * wider than its line reads as belonging to whatever is next to it.
 *
 * `width` is how wide the words are drawn; `lines` is every edge on the
 * board, this one included.
 */
export function edgeLabelPlace(
  points: readonly ElkPoint[],
  plates: Iterable<NodeBox>,
  width: number,
  lines: Iterable<{ points: readonly ElkPoint[] }>,
): LabelPlace | null {
  const obstacles = [...plates].map(plateRect);
  const segments = [...lines].flatMap((line) => segmentRects(line.points));
  let best: { place: LabelPlace; length: number } | null = null;
  for (let i = 0; i + 1 < points.length; i += 1) {
    const from = points[i];
    const to = points[i + 1];
    if (from === undefined || to === undefined) {
      continue;
    }
    const mid = { x: (from.x + to.x) / 2, y: (from.y + to.y) / 2 };
    const length = Math.abs(to.x - from.x) + Math.abs(to.y - from.y);
    // A sloped line (an edge the engine did not route) is labelled as a
    // horizontal one is: above its middle.
    const upright = from.x === to.x && from.y !== to.y;
    if (!upright && length < width) {
      continue;
    }
    const box: Rect = upright
      ? {
          left: mid.x + LABEL_GAP,
          top: mid.y - LABEL_HEIGHT / 2,
          right: mid.x + LABEL_GAP + width,
          bottom: mid.y + LABEL_HEIGHT / 2,
        }
      : {
          left: mid.x - width / 2,
          top: mid.y - LABEL_GAP - LABEL_HEIGHT,
          right: mid.x + width / 2,
          bottom: mid.y - LABEL_GAP,
        };
    if ([...obstacles, ...segments].some((other) => overlaps(box, other))) {
      continue;
    }
    if (best === null || length > best.length) {
      best = {
        length,
        place: upright
          ? { x: box.left, y: mid.y + LABEL_HEIGHT / 2 - LABEL_CLEARANCE, anchor: "start" }
          : { x: mid.x, y: mid.y - LABEL_GAP, anchor: "middle" },
      };
    }
  }
  return best?.place ?? null;
}

function plateRect(plate: NodeBox): Rect {
  return {
    left: plate.x,
    top: plate.y,
    right: plate.x + plate.width,
    bottom: plate.y + plate.height,
  };
}

/** Each segment of a polyline as the box it spans (a line for an orthogonal one). */
function segmentRects(points: readonly ElkPoint[]): Rect[] {
  const rects: Rect[] = [];
  for (let i = 0; i + 1 < points.length; i += 1) {
    const from = points[i];
    const to = points[i + 1];
    if (from === undefined || to === undefined) continue;
    rects.push({
      left: Math.min(from.x, to.x),
      top: Math.min(from.y, to.y),
      right: Math.max(from.x, to.x),
      bottom: Math.max(from.y, to.y),
    });
  }
  return rects;
}

/** Whether `other` comes within the clearance of the label's box. */
function overlaps(box: Rect, other: Rect): boolean {
  return (
    other.left < box.right + LABEL_CLEARANCE &&
    other.right > box.left - LABEL_CLEARANCE &&
    other.top < box.bottom + LABEL_CLEARANCE &&
    other.bottom > box.top - LABEL_CLEARANCE
  );
}
