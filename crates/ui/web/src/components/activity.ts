import type {
  MaintenanceRow,
  ReplicationPhaseView,
  ReplicationsView,
  RestoreRow,
  RunStatusView,
  SnapshotRow,
} from "../api/types";
import { EMPTY_CELL, elapsedSeconds, humanBytes, humanDuration } from "../util/format";
import { type Lamp, healthLamp } from "./health";
import type { InspectTarget } from "./inspect";
import { parseRef } from "./kind";
import { replicationHealth, replicationStateLabel } from "./replication";
import { restorePhaseLamp } from "./restore";
import { snapshotPhaseLamp } from "./snapshot";

/**
 * The overview's "Recent activity": every run the fleet has made, of every
 * kind, as one timeline — newest first, nothing held back.
 *
 * A row is one run: a snapshot or a restore (each is its own run), a
 * replication's last pass (or, while it is failing, the failure, dated from
 * when it began), a maintenance object's last quick and last full run. Something that has never run has no place on a timeline and is left
 * out rather than dated "never".
 */
export interface ActivityItem {
  target: InspectTarget;
  /** How the run ended, in its own word ("Succeeded", "Failed", "Running"). */
  lamp: Lamp;
  /** What ran: "photos → nas · 2.0 KiB · took 30s". */
  what: string;
  /** RFC3339 instant it finished, or started when it has not finished. */
  at: string;
}

export interface ActivitySources {
  snapshots?: readonly SnapshotRow[] | undefined;
  restores?: readonly RestoreRow[] | undefined;
  replications?: ReplicationsView | undefined;
  maintenance?: readonly MaintenanceRow[] | undefined;
}

/** A wire reference (`Repository/media/nas`) → its name; anything else as written. */
function refName(ref: string | null | undefined): string | null {
  if (ref === null || ref === undefined || ref.length === 0) return null;
  return parseRef(ref)?.name ?? ref;
}

/** "took 30s", or nothing for a run without a measurable duration (running, skewed). */
function took(start: string | null | undefined, end: string | null | undefined): string | null {
  const seconds = elapsedSeconds(start, end);
  return seconds === null ? null : `took ${humanDuration(seconds)}`;
}

function bytes(n: number | null | undefined): string | null {
  const text = humanBytes(n);
  return text === EMPTY_CELL ? null : text;
}

/** Parts joined with a middle dot, the absent ones dropped. */
function line(...parts: (string | null)[]): string {
  return parts.filter((p): p is string => p !== null && p.length > 0).join(" · ");
}

function arrow(from: string | null, to: string | null): string | null {
  if (from === null && to === null) return null;
  return `${from ?? "?"} → ${to ?? "?"}`;
}

const SUCCEEDED: Lamp = { ...healthLamp("healthy"), word: "Succeeded" };
const FAILED: Lamp = { ...healthLamp("failed"), word: "Failed" };

function maintenanceRun(
  m: MaintenanceRow,
  run: RunStatusView,
  tier: "Quick" | "Full",
): ActivityItem | null {
  if (!run.lastRunAt) return null;
  return {
    target: { kind: "maintenance", namespace: m.namespace, name: m.name },
    lamp: run.consecutiveFailures > 0 ? FAILED : SUCCEEDED,
    what: `${tier} maintenance of ${refName(m.repository) ?? m.name}`,
    at: run.lastRunAt,
  };
}

/** As much of either replication row as dating its last pass needs. */
interface ReplicationPass {
  phase?: ReplicationPhaseView | null;
  suspended: boolean;
  lastReplicated?: string | null;
  failingSince?: string | null;
}

/**
 * A replication's place on the timeline: its lamp, and the instant that lamp
 * is true of.
 *
 * `lastReplicated` is the last pass that *succeeded*. A replication that is
 * failing now is not dated by it — that would print "Failed" beside the time
 * of its last success, days ago, and sort a failure that began this morning
 * under everything since. It is dated by `failingSince`, when it went wrong;
 * and its counters, which also describe the last success, are left off.
 *
 * `null` leaves it off the timeline: it has never copied anything, or it is
 * failing and the server did not say since when — it is still in "Needs
 * attention", which does not need a date.
 */
function replicationRun(row: ReplicationPass): { lamp: Lamp; at: string; failing: boolean } | null {
  const health = replicationHealth(row.phase, row.suspended);
  const failing = health === "failed";
  const at = failing ? row.failingSince : row.lastReplicated;
  if (!at) return null;
  return {
    lamp: { ...healthLamp(health), word: replicationStateLabel(row.phase, row.suspended) },
    at,
    failing,
  };
}

export function activity(sources: ActivitySources): ActivityItem[] {
  const items: ActivityItem[] = [];
  for (const s of sources.snapshots ?? []) {
    const at = s.endTime ?? s.startTime;
    if (!at) continue;
    items.push({
      target: { kind: "snapshot", namespace: s.namespace, name: s.name },
      lamp: snapshotPhaseLamp(s.phase),
      what: line(
        arrow(s.policy ?? null, refName(s.repository)),
        bytes(s.sizeBytes),
        took(s.startTime, s.endTime),
      ),
      at,
    });
  }
  for (const r of sources.restores ?? []) {
    const at = r.endTime ?? r.startTime;
    if (!at) continue;
    items.push({
      target: { kind: "restore", namespace: r.namespace, name: r.name },
      lamp: restorePhaseLamp(r.phase),
      what: line(
        arrow(refName(r.repository), r.targetKind),
        bytes(r.bytesRestored),
        took(r.startTime, r.endTime),
      ),
      at,
    });
  }
  for (const r of sources.replications?.repository ?? []) {
    const run = replicationRun(r);
    if (run === null) continue;
    items.push({
      target: { kind: "repositoryReplication", namespace: r.namespace, name: r.name },
      lamp: run.lamp,
      what: line(
        arrow(refName(r.source), r.destinationBackend ?? null),
        run.failing ? null : bytes(r.lastReplicatedBytes),
      ),
      at: run.at,
    });
  }
  for (const r of sources.replications?.snapshot ?? []) {
    const run = replicationRun(r);
    if (run === null) continue;
    const copied =
      !run.failing && r.snapshotsCopied !== null && r.snapshotsCopied !== undefined
        ? `${String(r.snapshotsCopied)} copied`
        : null;
    items.push({
      target: { kind: "snapshotReplication", namespace: r.namespace, name: r.name },
      lamp: run.lamp,
      what: line(arrow(refName(r.source), refName(r.destination)), copied),
      at: run.at,
    });
  }
  for (const m of sources.maintenance ?? []) {
    for (const item of [maintenanceRun(m, m.quick, "Quick"), maintenanceRun(m, m.full, "Full")]) {
      if (item !== null) items.push(item);
    }
  }
  return items.sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
}
