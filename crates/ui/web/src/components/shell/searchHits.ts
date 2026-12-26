import type { ObjectKind } from "../../api/types";

/** One object the search found. */
export interface Hit {
  kind: ObjectKind;
  name: string;
  namespace?: string | undefined;
}

/** How well a name answers what was typed: lower is better. */
function rank(name: string, term: string): number {
  const folded = name.toLowerCase();
  if (folded === term) return 0;
  if (folded.startsWith(term)) return 1;
  return 2;
}

/**
 * The hits to show, best first, and how many were left out.
 *
 * The object someone types the name of must not be pushed off the list by
 * eight others that merely contain it: an exact name leads, then names that
 * start with what was typed, then the rest — across every kind, so a policy
 * called `nightly` is above ten snapshots called `…-nightly-…`. Within a rank
 * the given order (kind by kind) is kept. The cut is made after ranking.
 *
 * `held` is matches the server did not send (the snapshot search is capped);
 * they count towards "more" so the list never looks complete when it is not.
 */
export function rankHits(
  hits: readonly Hit[],
  typed: string,
  max: number,
  held = 0,
): { shown: Hit[]; more: number } {
  const term = typed.trim().toLowerCase();
  const ranked = hits
    .map((hit, index) => ({ hit, index, rank: rank(hit.name, term) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map(({ hit }) => hit);
  const shown = ranked.slice(0, max);
  return { shown, more: ranked.length - shown.length + held };
}
