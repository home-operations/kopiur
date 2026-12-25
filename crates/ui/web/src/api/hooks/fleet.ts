/**
 * Reads about the scope as a whole: who the caller is, the namespaces, the
 * overview, status, the graph, the doctor, the gate registry and an object's
 * events.
 */

import { withQuery } from "../client";
import type {
  DoctorReportView,
  EventRow,
  GateDescriptor,
  Me,
  NamespaceSummary,
  OverviewView,
  RepositoryGraph,
  StatusOverview,
} from "../types";
import { overviewBusy, statusBusy } from "./busy";
import { type ReadOptions, useApiQuery } from "./core";
import {
  type DoctorParams,
  type EventParams,
  type Namespace,
  paths,
  queryKeys,
  staleTime,
} from "./keys";
import { POLL } from "./polling";

/**
 * Who am I, and what may I do *in this namespace*. Re-asked per namespace:
 * with no namespace the review is cluster-scoped, and a user holding only a
 * namespaced RoleBinding would see everything disabled.
 */
export function useMe(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<Me>(queryKeys.me(namespace), withQuery(paths.me, { namespace }), {
    staleTime: staleTime.me,
    ...options,
  });
}

/** Namespaces holding kopiur objects the caller may see — the switcher's list. */
export function useNamespaces(options: ReadOptions = {}) {
  return useApiQuery<NamespaceSummary[]>(queryKeys.namespaces(), paths.namespaces, {
    staleTime: staleTime.list,
    poll: { idle: POLL.slow, steady: true },
    ...options,
  });
}

/** The fleet by kind: per-kind health tallies for the scope. */
export function useOverview(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<OverviewView>(
    queryKeys.overview(namespace),
    withQuery(paths.overview, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: overviewBusy }, ...options },
  );
}

export function useStatus(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<StatusOverview>(
    queryKeys.status(namespace),
    withQuery(paths.status, { namespace }),
    { staleTime: staleTime.list, poll: { idle: POLL.idle, busy: statusBusy }, ...options },
  );
}

export function useGraph(namespace: Namespace, options: ReadOptions = {}) {
  return useApiQuery<RepositoryGraph>(
    queryKeys.graph(namespace),
    withQuery(paths.graph, { namespace }),
    // The slow pace, and never the busy one: the board is about what exists
    // and what points where, which a running snapshot does not change.
    { staleTime: staleTime.topology, poll: { idle: POLL.slow / 2, steady: true }, ...options },
  );
}

/**
 * `checks` is comma-separated on the wire, not a repeated key: the handler
 * deserializes with `serde_urlencoded`, which has no sequence support, and
 * the query is `deny_unknown_fields`. The key carries the subset because it
 * changes the answer — a cached full report must never be served to a caller
 * that asked for less, or the other way round.
 *
 * **Only a subset polls**, and slowly. The whole suite includes a dry-run
 * admission create, a Secret read per credential reference and a cluster-wide
 * Events list; it runs when the doctor page is opened or its Run button is
 * pressed, never on a timer. The overview's subset (`OVERVIEW_DOCTOR_CHECKS`)
 * leaves those out, which is what makes it cheap enough to repeat.
 */
export function useDoctor(params: DoctorParams, options: ReadOptions = {}) {
  const { checks, ...rest } = params;
  return useApiQuery<DoctorReportView>(
    queryKeys.doctor(params),
    withQuery(paths.doctor, {
      ...rest,
      checks: checks !== undefined ? checks.join(",") : undefined,
    }),
    {
      staleTime: staleTime.doctor,
      poll: checks !== undefined ? { idle: POLL.slow, steady: true } : undefined,
      ...options,
    },
  );
}

/** The static gate registry; it changes only with a release. */
export function useGates(options: ReadOptions = {}) {
  return useApiQuery<GateDescriptor[]>(queryKeys.gates(), paths.gates, {
    staleTime: staleTime.gates,
    ...options,
  });
}

/** One object's events, for a detail drawer where all three are known. */
export function useEvents(params: EventParams, options: ReadOptions = {}) {
  return useApiQuery<EventRow[]>(queryKeys.events(params), withQuery(paths.events, { ...params }), {
    staleTime: staleTime.detail,
    poll: { idle: POLL.idle },
    ...options,
  });
}
