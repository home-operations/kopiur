import type {
  MaintenanceRow,
  ObjectKind,
  PolicyRow,
  RepositoryReplicationRow,
  RepositorySummary,
  RestoreRow,
  ScheduleRow,
  SnapshotReplicationRow,
  SnapshotRow,
} from "../api/types";
import { elapsedSeconds, humanBytes, humanDuration, relativeTime } from "../util/format";
import { admitsText } from "./admits";
import { countFact } from "./countFact";
import { type Lamp, healthLamp, loudLamp } from "./health";
import { policyState, policyStateLamp, policyStateNote } from "./policy";
import { parseRef } from "./kind";
import { replicationHealth, replicationStateLabel } from "./replication";
import { storageFact } from "./repository";
import { restorePhaseLamp } from "./restore";
import { scheduleState, scheduleStateLamp } from "./schedule";
import { originLabel, snapshotPhaseLamp } from "./snapshot";
import type { Stat } from "./StatStrip";

/** One object, as the row the server sent for its kind. */
export type CardRow =
  | { kind: "repository" | "clusterRepository"; row: RepositorySummary }
  | { kind: "snapshotPolicy"; row: PolicyRow }
  | { kind: "snapshotSchedule"; row: ScheduleRow }
  | { kind: "snapshot"; row: SnapshotRow }
  | { kind: "restore"; row: RestoreRow }
  | { kind: "maintenance"; row: MaintenanceRow }
  | { kind: "repositoryReplication"; row: RepositoryReplicationRow }
  | { kind: "snapshotReplication"; row: SnapshotReplicationRow };

/** What a card shows: identity, its pill, one meta line and three facts. */
export interface CardFacts {
  kind: ObjectKind;
  name: string;
  namespace?: string | undefined;
  lamp: Lamp;
  meta: string;
  stats: readonly [Stat, Stat, Stat];
}

/** A run of consecutive failures as a loud pill, or `ok` when there are none. */
function failures(n: number, ok: Lamp): Lamp {
  return n > 0 ? loudLamp(`${String(n)} failed run${n === 1 ? "" : "s"}`) : ok;
}

/** Wire reference → its name, for a meta line. */
function refName(ref: string): string {
  return parseRef(ref)?.name ?? ref;
}

/**
 * The facts every object card shows, per kind — the `kinds.md` table of the
 * `kopiur-ui-design` skill. Exhaustive over {@link CardRow}: a new kind does
 * not compile until it says what its card carries.
 */
export function cardFacts(card: CardRow, now: Date): CardFacts {
  switch (card.kind) {
    case "repository":
    case "clusterRepository": {
      const r = card.row;
      const admits =
        r.admits !== null && r.admits !== undefined ? ` · ${admitsText(r.admits)}` : "";
      return {
        kind: card.kind,
        name: r.name,
        namespace: r.namespace ?? undefined,
        lamp: healthLamp(r.health),
        meta: `${r.backend ?? "backend not reported"} · ${r.mode}${admits}`,
        stats: [
          { label: "Snapshots", value: countFact(r.snapshotCount) },
          { label: "Stored", value: storageFact(r.access, humanBytes(r.totalSizeBytes)) },
          {
            label: "Last observed",
            value: r.lastObservedAt
              ? relativeTime(r.lastObservedAt, now)
              : { absent: "unreported", field: "repositoryLastObserved" },
          },
        ],
      };
    }
    case "snapshotPolicy": {
      const p = card.row;
      const state = policyState(p);
      const writes =
        p.repositories.length > 0
          ? `writes into ${p.repositories.map(refName).join(", ")}`
          : "names no repository";
      // The reason leads where a repository is not there (or not the caller's
      // to see): "writes into X" alone would read as if it did.
      const why =
        state.kind === "missing" || state.kind === "notVisible" ? policyStateNote(state) : null;
      return {
        kind: card.kind,
        name: p.name,
        namespace: p.namespace,
        lamp: policyStateLamp(state),
        meta: why !== null ? `${why} It ${writes}.` : writes,
        stats: [
          { label: "Live snapshots", value: countFact(p.activeSnapshotCount) },
          {
            label: "Last success",
            value: p.lastSuccessfulSnapshot
              ? relativeTime(p.lastSuccessfulSnapshot, now)
              : // Quiet: the pill already reads "Never succeeded".
                { absent: "quiet", text: "never" },
          },
          {
            label: "Last verified",
            value: p.lastVerified
              ? relativeTime(p.lastVerified, now)
              : // Quiet: the row cannot say verification was ever asked for.
                { absent: "quiet", text: "never verified" },
          },
        ],
      };
    }
    case "snapshotSchedule": {
      const s = card.row;
      const state = scheduleState(s);
      const cron = `${s.cron}${s.timezone ? ` · ${s.timezone}` : ""}`;
      return {
        kind: card.kind,
        name: s.name,
        namespace: s.namespace,
        lamp: scheduleStateLamp(state),
        // A gated schedule leads with why it cannot fire, in the gate's words.
        meta: state.kind === "gated" ? `${state.gate.message} · ${cron}` : cron,
        stats: [
          {
            label: "Next fire",
            value: s.nextFire ? relativeTime(s.nextFire, now) : { absent: "na" },
          },
          {
            label: "Last fire",
            value: s.lastFire
              ? relativeTime(s.lastFire, now)
              : { absent: "loud", text: "never fired" },
          },
          { label: "Failures", value: countFact(s.consecutiveFailures) },
        ],
      };
    }
    case "snapshot": {
      const s = card.row;
      const took = elapsedSeconds(s.startTime, s.endTime);
      const parts = [s.origin ? originLabel(s.origin) : null];
      if (s.pinned) parts.push("pinned");
      if (s.deletionPolicy) parts.push(s.deletionPolicy);
      return {
        kind: card.kind,
        name: s.name,
        namespace: s.namespace,
        lamp: snapshotPhaseLamp(s.phase),
        meta: parts.filter((p): p is string => p !== null).join(" · "),
        stats: [
          { label: "Size", value: humanBytes(s.sizeBytes) },
          { label: "Files", value: countFact(s.filesTotal) },
          { label: "Took", value: took === null ? { absent: "na" } : humanDuration(took) },
        ],
      };
    }
    case "restore": {
      const r = card.row;
      const took = elapsedSeconds(r.startTime, r.endTime);
      const claim = r.claims[0]?.pvc;
      return {
        kind: card.kind,
        name: r.name,
        namespace: r.namespace,
        lamp: restorePhaseLamp(r.phase),
        meta:
          claim === undefined
            ? `into ${r.targetKind}`
            : r.targetKind === "Pvc"
              ? `into new claim ${claim}`
              : `into ${claim}`,
        stats: [
          { label: "Restored", value: humanBytes(r.bytesRestored) },
          { label: "Files", value: countFact(r.filesRestored) },
          { label: "Took", value: took === null ? { absent: "na" } : humanDuration(took) },
        ],
      };
    }
    case "maintenance": {
      const m = card.row;
      const failed = m.quick.consecutiveFailures + m.full.consecutiveFailures;
      const reclaimed = m.full.lastContentReclaimedBytes ?? m.quick.lastContentReclaimedBytes;
      return {
        kind: card.kind,
        name: m.name,
        namespace: m.namespace,
        lamp: failures(failed, { ...healthLamp("healthy"), word: "OK" }),
        meta: m.managedByRepository
          ? `managed by ${refName(m.repository)}`
          : `for ${refName(m.repository)}`,
        stats: [
          {
            label: "Quick",
            value: m.quick.lastRunAt
              ? relativeTime(m.quick.lastRunAt, now)
              : { absent: "loud", text: "never run" },
          },
          {
            label: "Full",
            value: m.full.lastRunAt
              ? relativeTime(m.full.lastRunAt, now)
              : { absent: "loud", text: "never run" },
          },
          { label: "Reclaimed", value: humanBytes(reclaimed) },
        ],
      };
    }
    case "repositoryReplication": {
      const r = card.row;
      return {
        kind: card.kind,
        name: r.name,
        namespace: r.namespace,
        lamp: {
          ...healthLamp(replicationHealth(r.phase, r.suspended)),
          word: replicationStateLabel(r.phase, r.suspended),
        },
        meta: `every blob → ${r.destinationBackend ?? "backend"} · ${r.cron}`,
        stats: [
          {
            label: "Last replicated",
            value: r.lastReplicated
              ? relativeTime(r.lastReplicated, now)
              : { absent: "loud", text: "never replicated" },
          },
          { label: "Copied", value: humanBytes(r.lastReplicatedBytes) },
          { label: "Blobs", value: countFact(r.lastReplicatedBlobs) },
        ],
      };
    }
    case "snapshotReplication": {
      const r = card.row;
      return {
        kind: card.kind,
        name: r.name,
        namespace: r.namespace,
        lamp: {
          ...healthLamp(replicationHealth(r.phase, r.suspended)),
          word: replicationStateLabel(r.phase, r.suspended),
        },
        meta: `${refName(r.source)} → ${refName(r.destination)} · ${r.cron}`,
        stats: [
          { label: "Copied", value: countFact(r.snapshotsCopied) },
          { label: "Already there", value: countFact(r.alreadyPresent) },
          { label: "Failed", value: countFact(r.failed) },
        ],
      };
    }
  }
}
