/**
 * How often a read is repeated, so the console shows what the cluster is
 * doing without a reload.
 *
 * - **About every 5s while something is running** — the answer itself says so
 *   (`busy.ts`), or an action was just taken from this console
 *   (`noteAction`): what was asked for is about to start, and the read that
 *   will show it has usually not seen it yet.
 * - **Only while that work is moving.** An object can sit `Pending` on
 *   something only a person can fix — a gate, a missing Secret, a held
 *   deletion — and would otherwise hold a page at the busy pace for as long
 *   as it is open. So the busy pace is earned by *change*: once an in-flight
 *   answer has read the same for `POLL.settle`, it drops to the idle pace,
 *   and picks the busy one up again the moment anything moves.
 * - **At the idle pace otherwise** (20s for lists and open objects). A read
 *   marked `steady` stays at its idle pace always.
 * - **Never in a hidden tab.** TanStack skips an interval refetch while the
 *   page is not visible (`refetchIntervalInBackground: false`), and
 *   `refetchOnWindowFocus` catches up when it is looked at again.
 * - **Backing off when it fails.** Each failure in a row doubles the wait, up
 *   to a ceiling: an apiserver that is down is not helped by every open tab
 *   asking it again every five seconds. One good answer resets it.
 *
 * Polling is a property of the *hook*, not of its caller: a route that reads
 * a list gets a live list without having to remember to ask for one. A caller
 * may still pass `refetchInterval` (a number, or `false` to opt out).
 */

import type { Query, QueryClient } from "@tanstack/react-query";

import { type ApiProblemError, isApiProblemError } from "../client";

/** The paces, in milliseconds. */
export const POLL = {
  /** While something is running. */
  busy: 5_000,
  /** Lists, status, the overview and open objects, with nothing running. */
  idle: 20_000,
  /** Reads that cost more or change rarely: the topology, the overview's doctor subset. */
  slow: 60_000,
  /** The longest a failing read waits between tries. */
  ceiling: 120_000,
  /** How long after an action everything on screen is read at the busy pace. */
  boost: 30_000,
  /** How long work in flight may go without changing before it stops earning the busy pace. */
  settle: 60_000,
} as const;

/** How one read is polled. */
export interface Poll<T> {
  /** The wait between reads while nothing is running. */
  idle: number;
  /**
   * Whether this answer shows work in flight; absent, the read is never
   * "busy" on its own. A string is "yes, and this is what": a signature of
   * the work, for an answer that differs on every read (it carries a
   * timestamp) and so cannot be compared whole — see `settle` below.
   */
  busy?: ((data: T) => boolean | string) | undefined;
  /**
   * Keep to `idle` whatever is going on: never the busy pace, not even just
   * after an action. For a read that is slow because it costs something (the
   * overview's doctor subset) or because what it shows does not move with a
   * run (the topology). An action still re-reads it once, by invalidation.
   */
  steady?: boolean | undefined;
}

/** The wait before the next read. */
export function pollDelay({
  busy,
  idle,
  failures,
}: {
  busy: boolean;
  idle: number;
  failures: number;
}): number {
  const base = busy ? Math.min(POLL.busy, idle) : idle;
  // 2^6 already exceeds the ceiling for every pace; the cap keeps the power small.
  return Math.min(base * 2 ** Math.min(failures, 6), POLL.ceiling);
}

/** Failures in a row, per query. Weak, so a collected query takes its count with it. */
const failures = new WeakMap<Query, number>();

/** Until when each client reads at the busy pace because an action was just taken. */
const boosts = new WeakMap<QueryClient, number>();

/** An action was just taken on this client: read at the busy pace for a while. */
export function noteAction(client: QueryClient, now: number = Date.now()): void {
  boosts.set(client, now + POLL.boost);
}

export function actionBoostUntil(client: QueryClient): number {
  return boosts.get(client) ?? 0;
}

/** Run one read for the query under `queryKey`, counting its failures in a row. */
export async function countingFailures<T>(
  client: QueryClient,
  queryKey: readonly unknown[],
  read: () => Promise<T>,
): Promise<T> {
  // Found before the read: by the time it settles the query may be gone.
  const query = client.getQueryCache().find({ queryKey, exact: true });
  try {
    const data = await read();
    if (query !== undefined) failures.delete(query);
    return data;
  } catch (error: unknown) {
    // Only a problem counts: an aborted read (the component went away) is not
    // the server failing.
    if (query !== undefined && isApiProblemError(error)) {
      failures.set(query, (failures.get(query) ?? 0) + 1);
    }
    throw error;
  }
}

/**
 * Whether the answer shows work in flight. The body is whatever the server
 * sent — the types are a claim about it, checked nowhere at runtime — so a
 * shape the predicate cannot read is "nothing running", never a thrown error
 * inside TanStack's timer: the pace is a convenience, and the page that
 * renders the same body is where a malformed one is reported.
 */
function showsWork<T>(poll: Poll<T>, data: T | undefined): boolean | string {
  if (data === undefined || poll.busy === undefined) {
    return false;
  }
  try {
    return poll.busy(data);
  } catch {
    return false;
  }
}

/** The work each query last showed, and since when it has looked like that. */
const moving = new WeakMap<Query, { mark: unknown; since: number }>();

/**
 * Whether the work this answer shows is still moving: it has changed within
 * `POLL.settle`. What "changed" compares is the predicate's signature when it
 * gave one, else the answer itself — TanStack hands back the very same object
 * when a read brings nothing new, so identity is enough.
 */
function stillMoving<T>(query: Query, poll: Poll<T>, data: T | undefined, at: number): boolean {
  const work = showsWork(poll, data);
  if (work === false) {
    moving.delete(query);
    return false;
  }
  const mark: unknown = work === true ? data : work;
  const held = moving.get(query);
  if (held === undefined || held.mark !== mark) {
    moving.set(query, { mark, since: at });
    return true;
  }
  return at - held.since < POLL.settle;
}

/**
 * TanStack's `refetchInterval` for a polled read: asked again after every
 * result, so the pace follows what the latest answer shows.
 */
export function pollInterval<T>(
  client: QueryClient,
  poll: Poll<T>,
  now: () => number = Date.now,
): (query: Query<T, ApiProblemError, T>) => number {
  return (query) => {
    // The maps are keyed by the query itself, whatever it is typed to hold.
    const key = query as unknown as Query;
    const at = now();
    // Asked first, always: it also keeps the record of when the work last moved.
    const working = stillMoving(key, poll, query.state.data, at);
    const busy = poll.steady !== true && (at < actionBoostUntil(client) || working);
    return pollDelay({ busy, idle: poll.idle, failures: failures.get(key) ?? 0 });
  };
}
