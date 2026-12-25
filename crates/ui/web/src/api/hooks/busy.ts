/**
 * Whether an answer shows work in flight — the one question the poller asks
 * of each read (`polling.ts`): while something is running the read is
 * repeated every few seconds, otherwise at the idle pace.
 *
 * "Running" is deliberately narrow: a phase that ends on its own, soon. A
 * state an object can sit in for good — a repository `Pending` on a missing
 * Secret, a replication `Pending` until its cron fires, a phase this bundle
 * has never seen — is not work in flight, and treating it as such would poll
 * a healthy fleet at the fast pace for ever.
 */

import { narrowStatusReport } from "../statusReport";
import type {
  MaintenanceRow,
  OverviewView,
  Page,
  PolicyDetail,
  PolicyRow,
  ReplicationsView,
  RepositoryDetail,
  RepositorySummary,
  RestoreDetail,
  RestoreRow,
  SnapshotDetail,
  SnapshotRow,
  StatusOverview,
} from "../types";

export function snapshotBusy(row: SnapshotRow): boolean {
  return row.phase === "pending" || row.phase === "running" || row.phase === "deleting";
}

export function snapshotsBusy(page: Page<SnapshotRow>): boolean {
  return page.items.some(snapshotBusy);
}

export function snapshotDetailBusy(detail: SnapshotDetail): boolean {
  return snapshotBusy(detail.row);
}

export function restoreBusy(row: RestoreRow): boolean {
  return row.phase === "pending" || row.phase === "resolving" || row.phase === "restoring";
}

export function restoresBusy(rows: readonly RestoreRow[]): boolean {
  return rows.some(restoreBusy);
}

export function restoreDetailBusy(detail: RestoreDetail): boolean {
  return restoreBusy(detail.row);
}

/** A manual run that was asked for and has not finished. */
export function maintenanceBusy(row: MaintenanceRow): boolean {
  const run = row.manualRun;
  return (
    run !== null &&
    run !== undefined &&
    typeof run.requestedAt === "string" &&
    run.requestedAt.length > 0 &&
    (run.completedAt === null || run.completedAt === undefined || run.completedAt.length === 0)
  );
}

export function maintenancesBusy(rows: readonly MaintenanceRow[]): boolean {
  return rows.some(maintenanceBusy);
}

export function replicationsBusy(view: ReplicationsView): boolean {
  return (
    view.repository.some((row) => row.phase === "replicating") ||
    view.snapshot.some((row) => row.phase === "replicating")
  );
}

/** A trigger the policy was handed and has not finished answering. */
export function policyBusy(row: PolicyRow): boolean {
  const phase = row.trigger?.phase;
  return phase === "pending" || phase === "running";
}

export function policiesBusy(rows: readonly PolicyRow[]): boolean {
  return rows.some(policyBusy);
}

export function policyDetailBusy(detail: PolicyDetail): boolean {
  return policyBusy(detail.row) || detail.recentSnapshots.some(snapshotBusy);
}

export function repositoryBusy(row: RepositorySummary): boolean {
  return row.phase === "initializing";
}

export function repositoriesBusy(rows: readonly RepositorySummary[]): boolean {
  return rows.some(repositoryBusy);
}

export function repositoryDetailBusy(detail: RepositoryDetail): boolean {
  return (
    repositoryBusy(detail.summary) ||
    (detail.maintenance !== null &&
      detail.maintenance !== undefined &&
      maintenanceBusy(detail.maintenance))
  );
}

/** The CLI's report counts non-terminal snapshots and restores. */
export function statusBusy(status: StatusOverview): boolean {
  const { inFlight } = narrowStatusReport(status.report);
  return (inFlight.snapshots ?? 0) > 0 || (inFlight.restores ?? 0) > 0;
}

/** A snapshot or a restore the operator has not finished with. */
export function overviewBusy(view: OverviewView): boolean {
  return view.kinds.some(
    (tally) =>
      (tally.kind === "snapshot" || tally.kind === "restore") &&
      tally.byHealth.some((entry) => entry.health === "pending" && entry.count > 0),
  );
}
