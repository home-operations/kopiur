/**
 * Where the SPA's reads live and what they are cached under: the stale time
 * per resource class, every `/api/v1` path, the read parameters, and the query
 * keys a mutation invalidates by.
 */

import { withQuery } from "../client";

/** Stale times per resource class, in milliseconds. */
export const staleTime = {
  topology: 30_000,
  list: 15_000,
  detail: 15_000,
  doctor: 60_000,
  me: 30_000,
  gates: 300_000,
  session: 10_000,
} as const;

const API = "/api/v1";

/** Every path the SPA requests, in one place. */
export const paths = {
  me: `${API}/me`,
  namespaces: `${API}/namespaces`,
  overview: `${API}/overview`,
  status: `${API}/status`,
  graph: `${API}/graph`,
  repositories: `${API}/repositories`,
  repository: (kindPath: string, name: string) =>
    `${API}/repositories/${encodeURIComponent(kindPath)}/${encodeURIComponent(name)}`,
  repositorySession: (kindPath: string, name: string) =>
    `${paths.repository(kindPath, name)}/session`,
  snapshots: `${API}/snapshots`,
  snapshot: (namespace: string, name: string) =>
    `${API}/snapshots/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
  snapshotRetention: (namespace: string, name: string) =>
    `${paths.snapshot(namespace, name)}/retention`,
  snapshotSession: (namespace: string, name: string) =>
    `${paths.snapshot(namespace, name)}/session`,
  snapshotTree: (namespace: string, name: string) => `${paths.snapshot(namespace, name)}/tree`,
  /**
   * A file download is a top-level navigation (an `<a href>`), never a
   * fetch — the browser streams it. Size limits come from `SessionInfo`, so
   * the table refuses an oversized entry before this URL is ever clicked.
   */
  snapshotFile: (namespace: string, name: string, path: string) =>
    withQuery(`${paths.snapshot(namespace, name)}/file`, { path }),
  policies: `${API}/policies`,
  policy: (namespace: string, name: string) =>
    `${API}/policies/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
  schedules: `${API}/schedules`,
  restores: `${API}/restores`,
  restore: (namespace: string, name: string) =>
    `${API}/restores/${encodeURIComponent(namespace)}/${encodeURIComponent(name)}`,
  maintenance: `${API}/maintenance`,
  replications: `${API}/replications`,
  doctor: `${API}/doctor`,
  gates: `${API}/gates`,
  events: `${API}/events`,
  actions: {
    snapshotNow: `${API}/actions/snapshot-now`,
    restore: `${API}/actions/restore`,
    suspend: `${API}/actions/suspend`,
    maintenanceRun: `${API}/actions/maintenance-run`,
    replicationRun: `${API}/actions/replication-run`,
    scanCatalog: `${API}/actions/scan-catalog`,
  },
} as const;

/** A namespace scope; `undefined` means cluster-wide. */
export type Namespace = string | undefined;

/** `GET /api/v1/snapshots` filters and window — the URL is the state. */
export interface SnapshotListParams {
  namespace?: string | undefined;
  repository?: string | undefined;
  repositoryKind?: string | undefined;
  repositoryNamespace?: string | undefined;
  policy?: string | undefined;
  origin?: string | undefined;
  phase?: string | undefined;
  /** Name contains this text (case-insensitive, literal); blank is no filter. */
  q?: string | undefined;
  offset?: number | undefined;
  limit?: number | undefined;
  /** The column to order by before paging (`-size` for descending); absent is newest first. */
  sort?: string | undefined;
}

/** `GET /api/v1/doctor` controls (addenda item 12: these live here, not on `/status`). */
export interface DoctorParams {
  namespace?: string | undefined;
  stuckThreshold?: number | undefined;
  failureLookback?: number | undefined;
  /**
   * Run only these checks, by `check_id`. Absent runs all ten.
   *
   * A **cost** control, not a display filter: the server skips the work an
   * unasked-for check would have done. A caller that names a subset gets a
   * shorter report, not one with the rest passing — so a screen that asks for
   * less must not present its row count as the whole verdict.
   */
  checks?: readonly string[] | undefined;
}

/** `GET /api/v1/events` — a per-object feed; all three are required. */
export interface EventParams {
  namespace: string;
  kind: string;
  name: string;
}

/** `GET …/tree` window. */
export interface TreeParams {
  path: string;
  offset?: number | undefined;
  limit?: number | undefined;
}

/**
 * Query keys, so a mutation can invalidate exactly the reads it changed.
 * Each key names the endpoint, then the parameters that change the answer.
 */
export const queryKeys = {
  me: (namespace: Namespace) => ["me", { namespace: namespace ?? null }] as const,
  namespaces: () => ["namespaces"] as const,
  overview: (namespace: Namespace) => ["overview", { namespace: namespace ?? null }] as const,
  status: (namespace: Namespace) => ["status", { namespace: namespace ?? null }] as const,
  graph: (namespace: Namespace) => ["graph", { namespace: namespace ?? null }] as const,
  repositories: (namespace: Namespace) =>
    ["repositories", { namespace: namespace ?? null }] as const,
  repository: (kindPath: string, name: string, namespace: Namespace) =>
    ["repositories", kindPath, name, { namespace: namespace ?? null }] as const,
  snapshots: (params: SnapshotListParams) => ["snapshots", params] as const,
  snapshot: (namespace: string, name: string) => ["snapshots", namespace, name] as const,
  snapshotRetention: (namespace: string, name: string) =>
    ["snapshots", namespace, name, "retention"] as const,
  snapshotSession: (namespace: string, name: string) =>
    ["snapshots", namespace, name, "session"] as const,
  /** Every directory listing of one snapshot, whatever its path and window. */
  snapshotTrees: (namespace: string, name: string) =>
    ["snapshots", namespace, name, "tree"] as const,
  snapshotTree: (namespace: string, name: string, params: TreeParams) =>
    ["snapshots", namespace, name, "tree", params] as const,
  policies: (namespace: Namespace) => ["policies", { namespace: namespace ?? null }] as const,
  policy: (namespace: string, name: string) => ["policies", namespace, name] as const,
  schedules: (namespace: Namespace) => ["schedules", { namespace: namespace ?? null }] as const,
  restores: (namespace: Namespace) => ["restores", { namespace: namespace ?? null }] as const,
  restore: (namespace: string, name: string) => ["restores", namespace, name] as const,
  maintenance: (namespace: Namespace) => ["maintenance", { namespace: namespace ?? null }] as const,
  replications: (namespace: Namespace) =>
    ["replications", { namespace: namespace ?? null }] as const,
  doctor: (params: DoctorParams) => ["doctor", params] as const,
  gates: () => ["gates"] as const,
  events: (params: EventParams) => ["events", params] as const,
} as const;
