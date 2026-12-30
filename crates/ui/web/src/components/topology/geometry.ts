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
  anchor: "middle" | "start" | "end";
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
  return place(points, [...plates].map(plateRect), width, [...lines], "clear");
}

/** What an edge has to say on the board: its label (a cron, a selector) and, when it is not healthy, its state's word. */
export interface EdgeWords {
  label?: string | null | undefined;
  status?: string | undefined;
}

/**
 * The words an edge is drawn with, and where.
 *
 * A healthy edge's label is a nicety: where it cannot be read it is left out
 * ({@link edgeLabelPlace}). **An edge's state is not.** A failed edge with no
 * word beside it says "failed" by its colour alone, which is the one thing
 * this console never does — so the state's word is always drawn, giving up
 * the rest in order: the label and the word where both are clear; the word
 * alone where it is clear; the word on either side of any segment, off every
 * plate, though another line may run under it (it is knocked out of the
 * line); and at the last, the word at the middle of the longest segment.
 *
 * `measure` is how wide a text is drawn.
 */
export function edgeLabel(
  words: EdgeWords,
  points: readonly ElkPoint[],
  plates: Iterable<NodeBox>,
  lines: Iterable<{ points: readonly ElkPoint[] }>,
  measure: (text: string) => number,
): (LabelPlace & { text: string }) | null {
  const status = words.status ?? "";
  const full = [words.label ?? "", status].filter((word) => word.length > 0).join(" · ");
  if (full.length === 0) return null;
  // Read more than once below, so no single-pass iterable is left half-read.
  plates = [...plates];
  const obstacles = [...plates].map(plateRect);
  const all = [...lines];
  const whole = edgeLabelPlace(points, plates, measure(full), all);
  if (whole !== null) return { ...whole, text: full };
  if (status.length === 0) return null;
  const word =
    place(points, obstacles, measure(status), all, "clear") ??
    place(points, obstacles, measure(status), all, "offPlates") ??
    place(points, obstacles, measure(status), all, "anywhere");
  return word === null ? null : { ...word, text: status };
}

/**
 * How much a label may touch: nothing (`clear`); other lines but no plate,
 * on either side of a segment of any length (`offPlates`); or anything
 * (`anywhere`) — the longest segment, whatever is there.
 */
type Leniency = "clear" | "offPlates" | "anywhere";

function place(
  points: readonly ElkPoint[],
  plates: readonly Rect[],
  width: number,
  lines: readonly { points: readonly ElkPoint[] }[],
  leniency: Leniency,
): LabelPlace | null {
  const segments = leniency === "clear" ? lines.flatMap((line) => segmentRects(line.points)) : [];
  const obstacles = leniency === "anywhere" ? [] : [...plates, ...segments];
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
    if (leniency === "clear" && !upright && length < width) {
      continue;
    }
    if (best !== null && length <= best.length) {
      continue;
    }
    // The side a label prefers — above a run, right of a rise — then, when
    // it may, the other.
    const sides: Side[] = leniency === "offPlates" ? ["near", "far"] : ["near"];
    for (const side of sides) {
      const candidate = labelAt(mid, width, upright, side);
      if (obstacles.some((other) => overlaps(candidate.box, other))) continue;
      best = { length, place: candidate.place };
      break;
    }
  }
  return best?.place ?? null;
}

type Side = "near" | "far";

/** A label's box and origin beside the middle of a segment, on one side of it. */
function labelAt(
  mid: ElkPoint,
  width: number,
  upright: boolean,
  side: Side,
): { box: Rect; place: LabelPlace } {
  if (upright) {
    const left = side === "near" ? mid.x + LABEL_GAP : mid.x - LABEL_GAP - width;
    return {
      box: {
        left,
        top: mid.y - LABEL_HEIGHT / 2,
        right: left + width,
        bottom: mid.y + LABEL_HEIGHT / 2,
      },
      place: {
        x: side === "near" ? left : left + width,
        y: mid.y + LABEL_HEIGHT / 2 - LABEL_CLEARANCE,
        anchor: side === "near" ? "start" : "end",
      },
    };
  }
  const top = side === "near" ? mid.y - LABEL_GAP - LABEL_HEIGHT : mid.y + LABEL_GAP;
  return {
    box: { left: mid.x - width / 2, top, right: mid.x + width / 2, bottom: top + LABEL_HEIGHT },
    place: {
      x: mid.x,
      y: side === "near" ? mid.y - LABEL_GAP : top + LABEL_HEIGHT - LABEL_CLEARANCE,
      anchor: "middle",
    },
  };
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
