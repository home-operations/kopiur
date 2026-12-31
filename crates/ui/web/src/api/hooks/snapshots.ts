/**
 * Snapshots: the list and its search, one snapshot, its retention plan, and
 * the actions on one.
 */

import { apiDelete, apiPost, withQuery } from "../client";
import type {
  ActionReceipt,
  Page,
  RetentionPlan,
  SnapshotDetail,
  SnapshotNowBody,
  SnapshotRow,
} from "../types";
import { snapshotDetailBusy, snapshotsBusy } from "./busy";
import { type ActionOptions, type ReadOptions, useApiMutation, useApiQuery } from "./core";
import { type Namespace, paths, queryKeys, type SnapshotListParams, staleTime } from "./keys";
import { POLL } from "./polling";

export function useSnapshots(params: SnapshotListParams, options: ReadOptions = {}) {
  return useApiQuery<Page<SnapshotRow>>(
    queryKeys.snapshots(params),
    withQuery(paths.snapshots, { ...params }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: snapshotsBusy }, ...options },
  );
}

/** The shortest query worth sending: one character matches nearly everything. */
export const SEARCH_MIN_CHARS = 2;

/**
 * Snapshots whose name contains `q`, for the object search. Ten at most —
 * the search shows a handful of matches, not a list page — and nothing is
 * asked until `q` has {@link SEARCH_MIN_CHARS} non-blank characters.
 */
export function useSnapshotSearch(q: string, namespace: Namespace, options: ReadOptions = {}) {
  const term = q.trim();
  return useSnapshots(
    { q: term, namespace: namespace ?? undefined, limit: 10 },
    {
      // A search answers what was typed, once; it is not a list being watched.
      refetchInterval: false,
      ...options,
      enabled: (options.enabled ?? true) && term.length >= SEARCH_MIN_CHARS,
    },
  );
}

export function useSnapshot(namespace: string, name: string, options: ReadOptions = {}) {
  return useApiQuery<SnapshotDetail>(
    queryKeys.snapshot(namespace, name),
    paths.snapshot(namespace, name),
    {
      staleTime: staleTime.detail,
      poll: { idle: POLL.idle, busy: snapshotDetailBusy },
      ...options,
    },
  );
}

/** The bucketed GFS plan (addenda item 21) — not `SnapshotDetail.retentionPreview`. */
export function useSnapshotRetention(namespace: string, name: string, options: ReadOptions = {}) {
  return useApiQuery<RetentionPlan>(
    queryKeys.snapshotRetention(namespace, name),
    paths.snapshotRetention(namespace, name),
    { staleTime: staleTime.detail, ...options },
  );
}

/** `POST /actions/snapshot-now` → 201. `pin` is required and permanent; ask for it. */
export function useSnapshotNow(options: ActionOptions<SnapshotNowBody> = {}) {
  return useApiMutation<ActionReceipt, SnapshotNowBody>({
    onSuccess: (_receipt, body) => options.onAccepted?.(body),
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.snapshotNow, body, init),
    describe: (body) => `Take a snapshot of ${body.namespace}/${body.policy}`,
    invalidates: (body) => [
      ["snapshots"],
      queryKeys.policy(body.namespace, body.policy),
      queryKeys.status(body.namespace),
      queryKeys.status(undefined),
    ],
  });
}

/**
 * `DELETE /snapshots/{ns}/{name}` → 202 with a receipt whose `note` may say
 * the delete is *held* by the repository's deletion breaker. Requested, not
 * done: word the confirmation that way and render the note.
 */
export function useDeleteSnapshot() {
  return useApiMutation<ActionReceipt, { namespace: string; name: string }>({
    mutationFn: ({ namespace, name }, init) =>
      apiDelete<ActionReceipt>(paths.snapshot(namespace, name), init),
    describe: ({ namespace, name }) => `Delete snapshot ${namespace}/${name}`,
    // `["snapshots"]` covers the list and this snapshot's own reads. The
    // policy that took it counts its snapshots and lists its recent runs.
    invalidates: () => [["snapshots"], ["policies"], ["repositories"], ["status"]],
  });
}
