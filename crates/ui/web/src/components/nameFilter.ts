/**
 * The name filter every list carries: `?q=`, matched against an object's name
 * and its namespace.
 *
 * Literal and case-insensitive, as the server's own `?q=` is
 * (`api/snapshots/query.rs`): `%` and `*` are characters, not wildcards, so a
 * search finds the name that was typed. `media/nas` matches the qualified
 * name too, because that is how a name is pasted out of `kubectl`.
 */

/** A row a name filter can read. */
export interface Named {
  name: string;
  namespace?: string | null | undefined;
}

/**
 * `?q=` as the reader wrote it, trimmed — **total over `unknown`**: the router
 * parses `?q=3` to a number before a route sees it.
 */
export function nameQuery(value: unknown): string | undefined {
  const text =
    typeof value === "string"
      ? value.trim()
      : typeof value === "number" || typeof value === "boolean"
        ? String(value)
        : "";
  return text.length > 0 ? text : undefined;
}

/** Whether `row` is one the filter keeps. No filter keeps every row. */
export function matchesName(query: string | undefined, row: Named): boolean {
  const needle = query?.trim().toLowerCase() ?? "";
  if (needle.length === 0) return true;
  const name = row.name.toLowerCase();
  const namespace = row.namespace?.toLowerCase() ?? "";
  return (
    name.includes(needle) ||
    namespace.includes(needle) ||
    (namespace.length > 0 && `${namespace}/${name}`.includes(needle))
  );
}

/** The rows the filter keeps, in the order they came. */
export function filterByName<Row extends Named>(
  rows: readonly Row[],
  query: string | undefined,
): Row[] {
  return rows.filter((row) => matchesName(query, row));
}

/** "3 of 8" — how many rows a filter left; nothing to say when it left them all. */
export function filteredCount(shown: number, total: number): string | undefined {
  return shown === total ? undefined : `${String(shown)} of ${String(total)}`;
}
