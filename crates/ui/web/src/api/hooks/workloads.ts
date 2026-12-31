/**
 * The objects that do the work — policies, schedules, restores, maintenance
 * and replications — and the actions that drive them (restore, suspend, run).
 */

import { apiPost, withQuery } from "../client";
import type {
  ActionReceipt,
  MaintenanceRow,
  MaintenanceRunBody,
  PolicyDetail,
  PolicyRow,
  ReplicationRunBody,
  ReplicationsView,
  RestoreBody,
  RestoreDetail,
  RestoreRow,
  ScheduleRow,
  SuspendBody,
} from "../types";
import {
  maintenancesBusy,
  policiesBusy,
  policyDetailBusy,
  replicationsBusy,
  restoreDetailBusy,
  restoresBusy,
} from "./busy";
import { type ActionOptions, type ReadOptions, useApiMutation, useApiQuery } from "./core";
import { type Namespace, paths, queryKeys, staleTime } from "./keys";
import { POLL } from "./polling";

export function usePolicies(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<PolicyRow[]>(
    queryKeys.policies(namespace),
    withQuery(paths.policies, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: policiesBusy }, ...options },
  );
}

export function usePolicy(namespace: string, name: string, options: ReadOptions = {}) {
  return useApiQuery<PolicyDetail>(
    queryKeys.policy(namespace, name),
    paths.policy(namespace, name),
    {
      staleTime: staleTime.detail,
      poll: { idle: POLL.idle, busy: policyDetailBusy },
      ...options,
    },
  );
}

export function useSchedules(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<ScheduleRow[]>(
    queryKeys.schedules(namespace),
    withQuery(paths.schedules, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle }, ...options },
  );
}

export function useRestores(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<RestoreRow[]>(
    queryKeys.restores(namespace),
    withQuery(paths.restores, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: restoresBusy }, ...options },
  );
}

export function useRestore(namespace: string, name: string, options: ReadOptions = {}) {
  return useApiQuery<RestoreDetail>(
    queryKeys.restore(namespace, name),
    paths.restore(namespace, name),
    { staleTime: staleTime.detail, poll: { idle: POLL.idle, busy: restoreDetailBusy }, ...options },
  );
}

export function useMaintenance(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<MaintenanceRow[]>(
    queryKeys.maintenance(namespace),
    withQuery(paths.maintenance, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: maintenancesBusy }, ...options },
  );
}

export function useReplications(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<ReplicationsView>(
    queryKeys.replications(namespace),
    withQuery(paths.replications, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: replicationsBusy }, ...options },
  );
}

/** `POST /actions/restore` → 201. The destructive lever is `overwrite`; name it. */
export function useCreateRestore(options: ActionOptions<RestoreBody> = {}) {
  return useApiMutation<ActionReceipt, RestoreBody>({
    onSuccess: (_receipt, body) => options.onAccepted?.(body),
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.restore, body, init),
    describe: (body) => `Create a restore in ${body.namespace}`,
    invalidates: (body) => [
      ["restores"],
      queryKeys.status(body.namespace),
      queryKeys.status(undefined),
    ],
  });
}

/** A suspend body's `kind` token (`suspendable.ts`), in the words a sentence uses. */
function suspendNoun(kind: string): string {
  return kind.replaceAll("-", " ");
}

/** "Schedule media/nightly", "Cluster repository shared": the object a suspend names. */
function suspendTarget(body: SuspendBody): string {
  const noun = suspendNoun(body.kind);
  const where = body.namespace !== null && body.namespace !== undefined ? `${body.namespace}/` : "";
  return `${noun.charAt(0).toUpperCase()}${noun.slice(1)} ${where}${body.name}`;
}

/** `POST /actions/suspend` → 200. Explicit `suspend: true|false`, never a toggle. */
export function useSuspend() {
  return useApiMutation<ActionReceipt, SuspendBody>({
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.suspend, body, init),
    // Which list a suspend touches depends on `kind`; a kind this bundle does
    // not know still invalidates every candidate rather than none.
    describe: (body) =>
      `${body.suspend ? "Suspend" : "Resume"} ${suspendNoun(body.kind)} ${
        body.namespace !== null && body.namespace !== undefined ? `${body.namespace}/` : ""
      }${body.name}`,
    // 200, not 202: the patch is the whole action, so the answer says it is
    // done. True of a no-op too — the note then says nothing was changed.
    done: (body) => `${suspendTarget(body)} ${body.suspend ? "suspended" : "resumed"}`,
    invalidates: () => [
      ["policies"],
      ["schedules"],
      ["repositories"],
      ["replications"],
      ["graph"],
      ["status"],
    ],
  });
}

/** `POST /actions/maintenance-run` → 202. */
export function useMaintenanceRun() {
  return useApiMutation<ActionReceipt, MaintenanceRunBody>({
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.maintenanceRun, body, init),
    describe: (body) =>
      `Run ${body.mode} maintenance on ${body.namespace}/${body.name ?? "its repository"}`,
    // A run changes what its repository reports too: its size, its index
    // blobs, and the maintenance block on the repository's own drawer.
    invalidates: () => [["maintenance"], ["repositories"], ["status"]],
  });
}

/** `POST /actions/replication-run` → 202. */
export function useReplicationRun() {
  return useApiMutation<ActionReceipt, ReplicationRunBody>({
    mutationFn: (body, init) => apiPost<ActionReceipt>(paths.actions.replicationRun, body, init),
    describe: (body) => `Run replication ${body.namespace}/${body.name}`,
    invalidates: () => [["replications"], ["graph"], ["status"]],
  });
}
