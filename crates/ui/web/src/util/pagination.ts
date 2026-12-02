/**
 * The window a paged listing describes — one rule for every pager in the
 * console (the snapshots list, the file browser), so "Showing 21–40 of 137"
 * and its two neighbours are computed the same way everywhere.
 */

/** Where a page sits: what the server answered for one request. */
export interface PageRequest {
  /** The offset the server answered for (its own, not the one asked for). */
  offset: number;
  /** The limit the server answered for; `<= 0` when it carries none. */
  limit: number;
  /** How many rows actually arrived on this page. */
  shown: number;
  /** How many rows the whole listing holds. */
  total: number;
}

/** Which slice of a listing is on screen, and where the neighbours start. */
export interface PageWindow {
  /** 1-based index of the first row shown; `0` when the page is empty. */
  first: number;
  /** 1-based index of the last row shown; `0` when the page is empty. */
  last: number;
  total: number;
  previousOffset: number | null;
  nextOffset: number | null;
}

/**
 * The window a page describes.
 *
 * The next offset steps by the rows actually returned, not by the requested
 * `limit`: a server that clamps `limit` (the browse tree clamps it to
 * `MAX_TREE_LIMIT`) would otherwise have the pager skip rows that were never
 * shown — for a backup console, silently skipping listed entries is the one
 * thing a pager must not do.
 *
 * An offset past the end is an empty page, which is a state and not an error:
 * it reads `0–0`, offers no next page, and its previous page steps back by
 * `limit` from the end of the listing, so Previous lands on the last rows that
 * exist rather than on another empty page. When the server carries no limit
 * either, the empty page has no step size at all (nothing was shown), so the
 * step falls back to one row: Previous lands on the last row that exists
 * (`total - 1`) instead of linking back to the same empty page.
 */
export function pageWindow({ offset, limit, shown, total }: PageRequest): PageWindow {
  const start = Math.max(0, offset);
  // Never 0: a zero step past the end would make Previous point at `total`,
  // which is the same empty page again.
  const step = limit > 0 ? limit : Math.max(1, shown);
  return {
    first: shown === 0 ? 0 : start + 1,
    last: shown === 0 ? 0 : start + shown,
    total,
    previousOffset: start > 0 ? Math.max(0, Math.min(start, total) - step) : null,
    nextOffset: shown > 0 && start + shown < total ? start + shown : null,
  };
}
