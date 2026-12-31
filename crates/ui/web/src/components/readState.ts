import { replacesData } from "../api/problem";
import type { Problem } from "../api/types";

/**
 * What a read has to show for itself, once "it failed" and "it has an answer"
 * stop being the same question.
 *
 * A query that refetches — on window focus, on a poll, after an action — can
 * fail while still holding the answer it got last time. Checking the failure
 * first would throw that answer away: a 503 that lasts a second would blank a
 * table, or unmount a drawer and the half-filled form inside it. So the
 * answer wins, and the failure rides along as `stale`, for a small notice
 * that says the data is old and offers a retry.
 *
 * Two failures do replace the answer, because showing it would be a lie
 * rather than merely old: a 403 (the caller may no longer see it) and a 404
 * (it is no longer there). The query client also drops the cached answer
 * when one arrives (`api/queryClient.ts`), so a later failure of another
 * kind cannot bring it back; the check here covers the render in between.
 *
 * `readState` is for a region that renders all of a read's states;
 * `visibleData` is for everything else drawn from it. Neither `query.data`
 * nor `query.isSuccess` should be read by a route or component: the first
 * outlives a refusal, the second is false through a mere blip.
 */
export type ReadState<T> =
  | { state: "loading" }
  | { state: "failed"; problem: Problem }
  | { state: "ready"; data: T; stale: StaleRead | null };

/** A refresh that failed over an answer that is still on screen. */
export interface StaleRead {
  problem: Problem;
  /** When the answer on screen was read, in epoch milliseconds. */
  at: number;
}

/** As much of a TanStack query result as the ladder reads. */
export interface ReadLike<T> {
  isError: boolean;
  error: { problem: Problem } | null;
  data: T | undefined;
  dataUpdatedAt: number;
}

export { replacesData };

export function readState<T>(query: ReadLike<T>): ReadState<T> {
  if (query.isError && query.error !== null) {
    const { problem } = query.error;
    if (query.data === undefined || replacesData(problem)) {
      return { state: "failed", problem };
    }
    // `dataUpdatedAt` is read only here: TanStack re-renders a component for
    // the fields it has read, and this one changes on every successful poll.
    return { state: "ready", data: query.data, stale: { problem, at: query.dataUpdatedAt } };
  }
  if (query.data === undefined) {
    return { state: "loading" };
  }
  return { state: "ready", data: query.data, stale: null };
}

/**
 * The answer a read may put on screen: its data, or `undefined` while there
 * is none **or once it may no longer be shown** (a 403 or a 404 on a
 * refresh).
 *
 * This is what to read instead of `query.data`, everywhere. TanStack keeps
 * the last answer in `data` through any failure, so a route that reads it
 * directly — for a verdict over the table, a row of counts, a card strip, a
 * drawer's pills, a picker's options — goes on showing a caller what the
 * cluster has just refused to show them, right beside the "not permitted"
 * state `QueryState` drew for the same read.
 */
export function visibleData<T>(query: ReadLike<T>): T | undefined {
  const read = readState(query);
  return read.state === "ready" ? read.data : undefined;
}
