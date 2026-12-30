import type { ReactNode } from "react";

import { ActionButton } from "./ActionButton";
import { EmptyState } from "./EmptyState";
import { NameFilter } from "./NameFilter";
import { filteredCount } from "./nameFilter";

/**
 * A list page's one row of tools, above its table: the name filter, the
 * page's other filters, how many rows the filters left, and — at the end —
 * the page's action and the table's Columns menu.
 *
 * It stays mounted while the table under it loads or is empty, so the field
 * a person is typing in is never taken away from them.
 */
export interface ListToolbarProps {
  /** What the page lists, plural: "repositories". */
  what: string;
  /** The applied name filter (`?q=`) and how to change it. */
  query: string | undefined;
  onQuery: (next: string) => void;
  /** Typing pause before a change is applied — for a list the server filters. */
  delay?: number | undefined;
  /** What the filter is matched against, when that is not a name (`NameFilter`). */
  by?: string | undefined;
  /** Rows on screen and rows in scope; said as "3 of 8" when they differ. */
  shown?: number | undefined;
  total?: number | undefined;
  /** The page's other filters, after the name. */
  children?: ReactNode;
  /** The page's action, before the Columns menu. */
  action?: ReactNode;
  /** Receives the element the table's Columns menu is drawn into. */
  toolsRef?: ((node: HTMLElement | null) => void) | undefined;
}

export function ListToolbar({
  what,
  query,
  onQuery,
  delay,
  by,
  shown,
  total,
  children,
  action,
  toolsRef,
}: ListToolbarProps) {
  const count =
    shown !== undefined && total !== undefined ? filteredCount(shown, total) : undefined;
  return (
    <section className="toolbar" aria-label="Filters">
      {/* Nothing in scope is nothing to filter: over an empty, loading or
          refused list the field would be a control with no effect. The row
          keeps its height, so the table does not jump when it arrives. */}
      {total === undefined || total > 0 || query !== undefined ? (
        <NameFilter what={what} value={query} onChange={onQuery} delay={delay} by={by} />
      ) : null}
      {children}
      {/* Always in the tree, so a change of count is announced. */}
      <span className="toolbar__count" role="status">
        {count}
      </span>
      {action}
      <div className="toolbar__end" ref={toolsRef} />
    </section>
  );
}

/**
 * The filters left nothing: says how many rows there are without them and
 * offers the way back, rather than an empty table that reads as "none exist".
 */
export function NoMatches({
  what,
  total,
  onClear,
  matched = "names and namespaces",
}: {
  /** What the page lists, plural: "repositories". */
  what: string;
  /** Rows in scope before filtering. */
  total: number;
  onClear: () => void;
  /** What the page's filter is matched against, plural. */
  matched?: string | undefined;
}) {
  return (
    <EmptyState
      title={`No ${what} match`}
      action={<ActionButton onClick={onClear}>Clear filters</ActionButton>}
    >
      None of the {total} in this scope {total === 1 ? "matches" : "match"}. The filter is matched
      as typed, against {matched}.
    </EmptyState>
  );
}
