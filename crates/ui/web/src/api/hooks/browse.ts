/** The snapshot file browser: its session (read, start, stop) and directory listings. */

import {
  type QueryClient,
  useQuery,
  useQueryClient,
  type UseQueryOptions,
} from "@tanstack/react-query";

import { apiDelete, apiFetch, apiPost, isApiProblemError, withQuery } from "../client";
import { browsed } from "../../components/browse/browsed";
import { isSessionRequired } from "../problem";
import type { DirListing, SessionCreateBody, SessionInfo } from "../types";
import { type ReadOptions, useApiMutation, useApiQuery } from "./core";
import { paths, queryKeys, staleTime, type TreeParams } from "./keys";
import { countingFailures, POLL, pollInterval } from "./polling";

/** `GET …/session`, with "no session" folded to `null` (see `useBrowseSession`). */
async function readSession(
  namespace: string,
  name: string,
  signal?: AbortSignal,
): Promise<SessionInfo | null> {
  try {
    return await apiFetch<SessionInfo>(
      paths.snapshotSession(namespace, name),
      signal !== undefined ? { signal } : {},
    );
  } catch (error: unknown) {
    if (isApiProblemError(error) && isSessionRequired(error.problem)) {
      return null;
    }
    throw error;
  }
}

/**
 * Ask, now, whether the snapshot's browse session is still running — for
 * something about to depend on it, such as a download. The answer lands in
 * the same cache entry `useBrowseSession` reads, so a session found gone
 * turns the page back into its prompt. Rejects with `ApiProblemError` when
 * the question could not be put.
 */
export function recheckBrowseSession(
  client: QueryClient,
  namespace: string,
  name: string,
): Promise<SessionInfo | null> {
  return client.query({
    queryKey: queryKeys.snapshotSession(namespace, name),
    queryFn: ({ signal }) => readSession(namespace, name, signal),
    staleTime: 0,
    retry: false,
  });
}

/**
 * The browse session for a snapshot, or `null` when none is running.
 *
 * `GET …/session` answers a `session-required` problem (as a 404) when no
 * session exists — that is a state, not an error, so it resolves to `null`
 * and the route renders "start a browse session". The check is on the
 * problem's type, never its status (addenda item 14).
 *
 * Polled at the idle pace, so a session that ended on its own — its deadline
 * passed, someone stopped it elsewhere — turns back into the prompt without
 * a reload.
 */
export function useBrowseSession(namespace: string, name: string, options: ReadOptions = {}) {
  const client = useQueryClient();
  const queryKey = queryKeys.snapshotSession(namespace, name);
  const queryOptions: UseQueryOptions<SessionInfo | null> = {
    queryKey,
    queryFn: ({ signal }) =>
      countingFailures(client, queryKey, () => readSession(namespace, name, signal)),
    staleTime: staleTime.session,
    retry: false,
    refetchIntervalInBackground: false,
    refetchInterval: pollInterval<SessionInfo | null>(client, { idle: POLL.idle }),
  };
  if (options.enabled !== undefined) {
    queryOptions.enabled = options.enabled;
  }
  if (options.refetchInterval !== undefined) {
    queryOptions.refetchInterval = options.refetchInterval;
  }
  return useQuery(queryOptions);
}

/** A directory listing through a running session; enable it once one exists. */
export function useSnapshotTree(
  namespace: string,
  name: string,
  params: TreeParams,
  options: ReadOptions = {},
) {
  return useApiQuery<DirListing>(
    queryKeys.snapshotTree(namespace, name, params),
    withQuery(paths.snapshotTree(namespace, name), { ...params }),
    { staleTime: staleTime.session, ...options },
  );
}

/**
 * `POST /snapshots/{ns}/{name}/session` → 201 with the session. Needs two grants.
 *
 * A new session forgets every listing read through the last one. They are
 * not merely stale: the listing that found the old session gone is cached as
 * a *failure* (`409 session-required`), and the page reads "the session has
 * ended" off that failure — so left in place it would go on saying so over
 * the session that was just started.
 */
export function useStartSession() {
  const client = useQueryClient();
  return useApiMutation<SessionInfo, { namespace: string; name: string; body: SessionCreateBody }>({
    mutationFn: ({ namespace, name, body }, init) =>
      apiPost<SessionInfo>(paths.snapshotSession(namespace, name), body, init),
    describe: ({ namespace, name }) => `Start a browse session on ${namespace}/${name}`,
    announce: "errors",
    // A repository lists the sessions holding it open, as stopping one knows.
    invalidates: ({ namespace, name }) => [
      queryKeys.snapshotSession(namespace, name),
      ["repositories"],
    ],
    // The sidebar's Browse line turns red on a failed start, green once one runs.
    onSuccess: (_session, { namespace, name }) => {
      browsed.started(`${namespace}/${name}`, true);
      void client.resetQueries({ queryKey: queryKeys.snapshotTrees(namespace, name) });
    },
    onError: (_error, { namespace, name }) => {
      browsed.started(`${namespace}/${name}`, false);
    },
  });
}

/** `DELETE /snapshots/{ns}/{name}/session` → 204, no body. */
export function useEndSession() {
  return useApiMutation<undefined, { namespace: string; name: string }>({
    mutationFn: ({ namespace, name }, init) =>
      apiDelete(paths.snapshotSession(namespace, name), init),
    describe: ({ namespace, name }) => `Stop the browse session on ${namespace}/${name}`,
    announce: "errors",
    invalidates: ({ namespace, name }) => [
      queryKeys.snapshotSession(namespace, name),
      ["repositories"],
    ],
  });
}
