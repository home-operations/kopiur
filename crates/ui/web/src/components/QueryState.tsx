import type { UseQueryResult } from "@tanstack/react-query";
import type { ReactNode } from "react";

import { ErrorState } from "./ErrorState";
import { LoadingState } from "./LoadingState";

/**
 * The page-state ladder every list route walks for its one read: a skeleton
 * while it loads, the problem with a Retry when it fails, the route's own
 * empty state when the answer holds nothing, and otherwise the content.
 *
 * One home for the order, so no route can check "empty" before "failed" (and
 * tell a reader whose read was refused that there is nothing here). The empty
 * state's words stay the route's: what "nothing" means differs per kind.
 */
export interface QueryStateProps<T> {
  /** The read this region renders. */
  query: UseQueryResult<T>;
  /** What is being read, for the skeleton and the error: "policies". */
  what: string;
  /** How many skeleton rows to draw while it loads. */
  rows?: number | undefined;
  /** Whether a successful answer holds nothing to show. */
  isEmpty: (data: T) => boolean;
  /** What to show for an empty answer — the route's `EmptyState`. */
  empty: ReactNode;
  /** The content, for a non-empty answer. */
  children: (data: T) => ReactNode;
}

export function QueryState<T>({ query, what, rows, isEmpty, empty, children }: QueryStateProps<T>) {
  if (query.isPending) {
    return <LoadingState what={what} rows={rows} />;
  }
  if (query.isError) {
    return (
      <ErrorState problem={query.error.problem} what={what} onRetry={() => void query.refetch()} />
    );
  }
  return isEmpty(query.data) ? empty : children(query.data);
}
