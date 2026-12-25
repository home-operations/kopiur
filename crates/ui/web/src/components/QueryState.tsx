import type { UseQueryResult } from "@tanstack/react-query";
import type { ReactNode } from "react";

import { ErrorState } from "./ErrorState";
import { LoadingState } from "./LoadingState";
import { readState } from "./readState";
import { StaleNotice } from "./StaleNotice";

/**
 * The page-state ladder every list route walks for its one read: a skeleton
 * while it loads, the problem with a Retry when it fails, the route's own
 * empty state when the answer holds nothing, and otherwise the content.
 *
 * A refresh that fails over an answer already on screen does not walk the
 * ladder back down: the answer stays, under a line saying it is old
 * (`readState.ts`). Only a 403 or a 404 replaces it.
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
  const read = readState(query);
  const retry = () => void query.refetch();
  // One shape for every rung — the notice's slot, then the body's — so a
  // skeleton the content also draws (a layout still running) is the same
  // element when the read lands, not a second one swapped in.
  return (
    <>
      {read.state === "ready" && read.stale !== null ? (
        <StaleNotice stale={read.stale} onRetry={retry} />
      ) : null}
      {read.state === "failed" ? (
        <ErrorState problem={read.problem} what={what} onRetry={retry} />
      ) : read.state === "loading" ? (
        <LoadingState what={what} rows={rows} />
      ) : isEmpty(read.data) ? (
        empty
      ) : (
        children(read.data)
      )}
    </>
  );
}
