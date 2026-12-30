/**
 * The two primitives every endpoint hook is built on — `useApiQuery` and
 * `useApiMutation` — and the `ApiProblemError` registration that types every
 * query's error.
 */

import {
  type QueryFilters,
  type QueryKey,
  useMutation,
  type UseMutationOptions,
  type UseMutationResult,
  useQuery,
  useQueryClient,
  type UseQueryOptions,
  type UseQueryResult,
} from "@tanstack/react-query";

import { type ApiInit, ApiProblemError, apiFetch } from "../client";
import { countingFailures, noteAction, type Poll, pollInterval } from "./polling";

declare module "@tanstack/react-query" {
  interface Register {
    defaultError: ApiProblemError;
  }
}

/** Options a route may pass to any read hook. */
export interface ReadOptions {
  enabled?: boolean | undefined;
  /**
   * Override the hook's own polling (`polling.ts`): a fixed interval, or
   * `false` for a reader that must not poll.
   */
  refetchInterval?: number | false | undefined;
  /**
   * Keep the last answer on screen while a read under a *different* key is
   * on its way — the next page, another order — when this says the old key
   * is still about the same thing. Returning `false` (another namespace)
   * drops it: one scope's rows are never shown under another's name.
   */
  keepPrevious?: ((previousKey: QueryKey) => boolean) | undefined;
}

/**
 * The read primitive every endpoint hook is built on: a query keyed by
 * `key`, fetched from `path`, cancelled through the client's `AbortSignal`
 * pass-through, typed to fail only with `ApiProblemError`. Retries are off —
 * a problem already says what to do, and retrying a 403 three times only
 * delays the not-permitted state.
 *
 * A hook that names a `poll` is re-read on that pace for as long as it is
 * mounted and the tab is visible; one that does not is read once and on
 * window focus, as before.
 */
export function useApiQuery<T>(
  key: QueryKey,
  path: string,
  options: { staleTime: number; poll?: Poll<T> | undefined } & ReadOptions,
): UseQueryResult<T> {
  const client = useQueryClient();
  const queryOptions: UseQueryOptions<T> = {
    queryKey: key,
    queryFn: ({ signal }) => countingFailures(client, key, () => apiFetch<T>(path, { signal })),
    staleTime: options.staleTime,
    retry: false,
    // A hidden tab asks for nothing; window focus catches it up.
    refetchIntervalInBackground: false,
  };
  if (options.enabled !== undefined) {
    queryOptions.enabled = options.enabled;
  }
  if (options.keepPrevious !== undefined) {
    const keep = options.keepPrevious;
    queryOptions.placeholderData = (previous, query) =>
      query !== undefined && keep(query.queryKey) ? previous : undefined;
  }
  if (options.refetchInterval !== undefined) {
    queryOptions.refetchInterval = options.refetchInterval;
  } else if (options.poll !== undefined) {
    queryOptions.refetchInterval = pollInterval(client, options.poll);
  }
  return useQuery(queryOptions);
}

/** How long after an action its reads are invalidated a second time. */
export const SECOND_INVALIDATION_MS = 2_000;

/**
 * What every action makes stale, whatever else it names: the overview's
 * tallies, and the doctor checks the overview shows — any object changing can
 * change either. Only a doctor *subset* (a key carrying `checks`): the full
 * suite does a dry-run admission create and is run by hand, never because a
 * button somewhere else was pressed (`fleet.ts`, `useDoctor`).
 */
const FLEET_READS: readonly QueryFilters[] = [
  { queryKey: ["overview"] },
  {
    queryKey: ["doctor"],
    predicate: (query) => {
      const params: unknown = query.queryKey[1];
      return (
        typeof params === "object" &&
        params !== null &&
        (params as { checks?: unknown }).checks !== undefined
      );
    },
  },
];

/**
 * What a form may ask of the action it submits: to be told the moment the
 * server accepts it, with the body that was accepted. Earlier than the
 * mutation settling (which waits on the refetches it triggers) and tied to
 * the submission, which a callback handed to `mutate` is not.
 */
export interface ActionOptions<TBody> {
  onAccepted?: ((body: TBody) => void) | undefined;
}

/** What a mutation needs to say about itself. */
export interface ApiMutationOptions<TData, TVariables> {
  mutationFn: (variables: TVariables, init: ApiInit) => Promise<TData>;
  /**
   * The query keys this mutation makes stale. Invalidated on success, *and*
   * on failure — a refused action may still have changed what the user should
   * be looking at (a breaker hold, a suspended parent) — and once more
   * `SECOND_INVALIDATION_MS` later. The overview and its doctor subset are
   * always added (`FLEET_READS`); no mutation needs to name them.
   */
  invalidates: (variables: TVariables) => readonly QueryKey[];
  onSuccess?: ((data: TData, variables: TVariables) => void) | undefined;
  onError?: ((error: ApiProblemError, variables: TVariables) => void) | undefined;
  /**
   * The action, worded for the toast that answers it: "Suspend schedule
   * media/nightly". Every mutation is answered by a toast from the query
   * client's cache (`queryClient.ts`), so every mutation names itself.
   */
  describe: (variables: TVariables) => string;
  /**
   * Only for an action that is complete when the request returns (a `200`
   * patch, not a `202` request): the toast's sentence, in place of
   * "… requested". Without it the answer is worded as requested.
   */
  done?: ((variables: TVariables) => string) | undefined;
  /** `errors`: only a refusal toasts; the success shows where it was asked. */
  announce?: "receipt" | "errors" | undefined;
}

/**
 * The mutation primitive: runs `mutationFn`, then invalidates the keys it
 * names. The caller receives the result (an `ActionReceipt` for every action;
 * a `SessionInfo` for a session start; nothing for a session stop) through
 * TanStack's `data`, so every dialog can render the receipt — `note`
 * included, which is where a "requested, not done" delete explains itself
 * (addenda item 19).
 */
export function useApiMutation<TData, TVariables>(
  options: ApiMutationOptions<TData, TVariables>,
): UseMutationResult<TData, ApiProblemError, TVariables> {
  const client = useQueryClient();
  const settle = (variables: TVariables) => {
    // What was asked for is about to start: read at the busy pace for a while.
    noteAction(client);
    const keys = options.invalidates(variables);
    const invalidate = () =>
      Promise.all([
        ...keys.map((queryKey) => client.invalidateQueries({ queryKey })),
        ...FLEET_READS.map((filter) => client.invalidateQueries(filter)),
      ]);
    // The server answers reads from a watch cache, which can trail the write
    // it just accepted: the first pass may read the world as it was. One more,
    // a little later, catches what the first missed.
    setTimeout(() => void invalidate(), SECOND_INVALIDATION_MS);
    return invalidate();
  };
  const mutationOptions: UseMutationOptions<TData, ApiProblemError, TVariables> = {
    mutationFn: (variables) => options.mutationFn(variables, {}),
    onSettled: (_data, _error, variables) => settle(variables),
    meta: {
      describe: (variables) => options.describe(variables as TVariables),
      ...(options.done !== undefined
        ? { done: (variables: unknown) => options.done?.(variables as TVariables) ?? "" }
        : {}),
      ...(options.announce !== undefined ? { announce: options.announce } : {}),
    },
  };
  if (options.onSuccess !== undefined) {
    mutationOptions.onSuccess = options.onSuccess;
  }
  if (options.onError !== undefined) {
    mutationOptions.onError = options.onError;
  }
  return useMutation(mutationOptions);
}
