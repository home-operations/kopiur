import { EMPTY_CELL, humanCount } from "../util/format";
import type { Absence } from "./StatStrip";

/**
 * A count for a card, drawer fact or stat strip: {@link humanCount}'s grouped
 * number, or — when the count is absent — the typed not-applicable absence
 * (rendered `—` by `AbsenceText`). Tables and plain text use `humanCount`'s
 * `EMPTY_CELL` directly; a card or stat never hand-types a glyph for an
 * absence ("the three absences" in the design primitives).
 */
export function countFact(n: number | null | undefined): string | Absence {
  const text = humanCount(n);
  return text === EMPTY_CELL ? { absent: "na" } : text;
}
