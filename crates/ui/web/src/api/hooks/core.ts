/**
 * The two primitives every endpoint hook is built on — `useApiQuery` and
 * `useApiMutation` — and the `ApiProblemError` registration that types every
 * query's error.
 */

import {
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
import { countingFailures, type Poll, pollInterval } from "./polling";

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
  if (options.refetchInterval !== undefined) {
    queryOptions.refetchInterval = options.refetchInterval;
  } else if (options.poll !== undefined) {
    queryOptions.refetchInterval = pollInterval(client, options.poll);
  }
  return useQuery(queryOptions);
}

/** What a mutation needs to say about itself. */
export interface ApiMutationOptions<TData, TVariables> {
  mutationFn: (variables: TVariables, init: ApiInit) => Promise<TData>;
  /**
   * The query keys this mutation makes stale. Invalidated on success, *and*
   * on failure — a refused action may still have changed what the user should
   * be looking at (a breaker hold, a suspended parent).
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
  const invalidate = (variables: TVariables) =>
    Promise.all(
      options.invalidates(variables).map((queryKey) => client.invalidateQueries({ queryKey })),
    );
  const mutationOptions: UseMutationOptions<TData, ApiProblemError, TVariables> = {
    mutationFn: (variables) => options.mutationFn(variables, {}),
    onSettled: (_data, _error, variables) => invalidate(variables),
    meta: {
      describe: (variables) => options.describe(variables as TVariables),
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
