/**
 * The two decisions that keep a tab list that outgrows its panel readable:
 * which edges have tabs beyond them (so the edge fades, and a cut-off name
 * reads as "more this way" rather than as a broken label), and how far to
 * scroll so the selected tab is fully in view.
 *
 * Pure, over the numbers a scroll box reports, so they are tested without a
 * layout engine (jsdom has none).
 */

/** Which edges of a scrolled tab list have tabs beyond them. */
export type TabsOverflow = "none" | "before" | "after" | "both";

/**
 * The edges with hidden tabs, given the list's `scrollLeft`, `clientWidth`
 * and `scrollWidth`. A sub-pixel remainder (fractional layout) is not
 * overflow.
 */
export function tabsOverflow(
  scrollLeft: number,
  clientWidth: number,
  scrollWidth: number,
): TabsOverflow {
  const before = scrollLeft > 1;
  const after = scrollLeft + clientWidth < scrollWidth - 1;
  if (before && after) return "both";
  if (before) return "before";
  if (after) return "after";
  return "none";
}

/**
 * The `scrollLeft` that brings a tab at `tabLeft` (`tabWidth` wide, both
 * relative to the list's scroll origin) fully into a list `clientWidth` wide,
 * clear of the faded edge by `margin`; `null` when it is already in view.
 */
export function revealScrollLeft(
  scrollLeft: number,
  clientWidth: number,
  tabLeft: number,
  tabWidth: number,
  margin: number,
): number | null {
  if (tabLeft - margin < scrollLeft) return Math.max(0, tabLeft - margin);
  const right = tabLeft + tabWidth + margin;
  if (right > scrollLeft + clientWidth) return right - clientWidth;
  return null;
}
