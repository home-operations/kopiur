import { afterEach, describe, expect, it, vi } from "vitest";

import type {
  MaintenanceRow,
  OriginView,
  PolicyRow,
  RepositoryReplicationRow,
  RepositorySummary,
  RestoreRow,
  ScheduleRow,
  SnapshotReplicationRow,
  SnapshotRow,
} from "../api/types";
import { cardFacts } from "./objectCard";

const NOW = new Date("2026-10-08T12:00:00Z");

const repo: RepositorySummary = {
  kind: "Repository",
  kindPath: "repository",
  name: "nas-offsite",
  namespace: "media",
  phase: "failed",
  health: "failed",
  backend: "S3",
  mode: "ReadWrite",
  serverBacked: false,
  suspended: false,
  snapshotCount: 41,
  totalSizeBytes: 19_756_849_152,
  lastObservedAt: "2026-10-08T09:00:00Z",
};
const policy: PolicyRow = {
  readinessMode: "reconciled",
  namespace: "kopiur-dev",
  name: "app-data",
  repositories: ["Repository/kopiur-dev/dev-repo"],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastSuccessfulSnapshot: "2026-10-08T11:56:00Z",
  activeSnapshotCount: 4,
};
const schedule: ScheduleRow = {
  readinessMode: "reconciled",
  namespace: "kopiur-dev",
  name: "app-data-frequent",
  policy: "app-data",
  cron: "H * * * *",
  suspended: false,
  nextFire: "2026-10-08T12:39:00Z",
  lastFire: "2026-10-08T11:39:00Z",
  gates: [],
  consecutiveFailures: 0,
};
const snapshot: SnapshotRow = {
  namespace: "kopiur-dev",
  name: "app-data-manual",
  phase: "succeeded",
  origin: "manual",
  pinned: true,
  sizeBytes: 2_097_152,
  filesTotal: 10,
  startTime: "2026-10-08T11:00:00Z",
  endTime: "2026-10-08T11:00:04Z",
};
const restore: RestoreRow = {
  namespace: "kopiur-dev",
  name: "app-data-restore",
  phase: "completed",
  targetKind: "Pvc",
  bytesRestored: 2_097_152,
  filesRestored: 10,
  startTime: "2026-10-08T11:00:00Z",
  endTime: "2026-10-08T11:00:16Z",
  claims: [{ pvc: "app-data-restored", phase: "Populated" }],
};
const maintenance: MaintenanceRow = {
  readinessMode: "reconciled",
  namespace: "kopiur-dev",
  name: "dev-repo",
  repository: "Repository/kopiur-dev/dev-repo",
  managedByRepository: true,
  quick: { lastRunAt: "2026-10-08T06:00:00Z", consecutiveFailures: 2 },
  full: { consecutiveFailures: 0 },
};
const repoRepl: RepositoryReplicationRow = {
  namespace: "kopiur-dev",
  name: "dev-repo-offsite",
  source: "Repository/kopiur-dev/dev-repo",
  destinationBackend: "S3",
  cron: "0 3 * * *",
  suspended: false,
  phase: "replicating",
  lastReplicated: "2026-10-07T03:00:00Z",
  lastReplicatedBytes: 1_288_490_189,
  lastReplicatedBlobs: 3104,
};
const snapRepl: SnapshotReplicationRow = {
  namespace: "kopiur-dev",
  name: "app-data-to-cluster",
  source: "Repository/kopiur-dev/dev-repo",
  destination: "ClusterRepository/dev-cluster-repo",
  cron: "15 * * * *",
  suspended: false,
  phase: "succeeded",
  snapshotsCopied: 3,
  alreadyPresent: 1,
  failed: 0,
};

const labels = (stats: readonly { label: string }[]) => stats.map((s) => s.label);

describe("cardFacts — each kind carries the three facts that say whether it is doing its job", () => {
  it("repository: snapshots, stored, last observed; links to its detail", () => {
    const f = cardFacts({ kind: "repository", row: repo }, NOW);
    expect(labels(f.stats)).toEqual(["Snapshots", "Stored", "Last observed"]);
    expect(f.meta).toBe("S3 · ReadWrite");
    expect(f.lamp.key).toBe("failed");
  });

  it("repository: an observation nothing writes is 'not reported', never a dash", () => {
    const f = cardFacts({ kind: "repository", row: { ...repo, lastObservedAt: null } }, NOW);
    expect(f.stats[2].value).toEqual({ absent: "unreported", field: "repositoryLastObserved" });
  });

  it("cluster repository: says which namespaces it admits, never a sentinel", () => {
    const f = cardFacts(
      {
        kind: "clusterRepository",
        row: {
          ...repo,
          kind: "ClusterRepository",
          kindPath: "cluster-repository",
          namespace: null,
          admits: "all",
        },
      },
      NOW,
    );
    expect(f.meta).toContain("admits all namespaces");
  });

  it("policy: never verified is worded quietly — the row cannot prove it was asked for", () => {
    const f = cardFacts({ kind: "snapshotPolicy", row: policy }, NOW);
    expect(labels(f.stats)).toEqual(["Live snapshots", "Last success", "Last verified"]);
    expect(f.stats[2].value).toEqual({ absent: "quiet", text: "never verified" });
    expect(f.lamp.word).toBe("Active");
  });

  it("policy: a missing repository is failed and named", () => {
    const f = cardFacts(
      {
        kind: "snapshotPolicy",
        row: { ...policy, health: "failed", missingRepositories: policy.repositories },
      },
      NOW,
    );
    expect(f.lamp).toMatchObject({ key: "failed", word: "Repository missing" });
    expect(f.meta).toContain("Repository/kopiur-dev/dev-repo does not exist");
  });

  it("policy: a repository the caller may not see is neutral", () => {
    const f = cardFacts(
      {
        kind: "snapshotPolicy",
        row: { ...policy, health: "unknown", notVisibleRepositories: policy.repositories },
      },
      NOW,
    );
    expect(f.lamp).toMatchObject({ key: "unknown", word: "Not visible to you" });
  });

  it("schedule: a gated schedule is failed, with the gate's message", () => {
    const gate = {
      condition: "Ready",
      reason: "PolicyNotFound",
      severity: "error" as const,
      message: "SnapshotPolicy app-data does not exist.",
    };
    const f = cardFacts({ kind: "snapshotSchedule", row: { ...schedule, gates: [gate] } }, NOW);
    expect(f.lamp).toMatchObject({ key: "failed", word: "Blocked" });
    expect(f.meta).toContain("SnapshotPolicy app-data does not exist.");
  });

  it("policy: an absent live-snapshot count is the typed absence, never a hand-typed dash", () => {
    const f = cardFacts(
      { kind: "snapshotPolicy", row: { ...policy, activeSnapshotCount: null } },
      NOW,
    );
    expect(f.stats[0].value).toEqual({ absent: "na" });
    const big = cardFacts(
      { kind: "snapshotPolicy", row: { ...policy, activeSnapshotCount: 12345 } },
      NOW,
    );
    expect(big.stats[0].value).toBe("12,345");
  });

  it("schedule: next fire, last fire, failures; a failing one wears its failure count", () => {
    const f = cardFacts(
      { kind: "snapshotSchedule", row: { ...schedule, consecutiveFailures: 3 } },
      NOW,
    );
    expect(labels(f.stats)).toEqual(["Next fire", "Last fire", "Failures"]);
    expect(f.lamp).toMatchObject({ key: "failed", word: "3 failed runs" });
  });

  it("snapshot: size, files, took — and an unrecognised phase is its raw word, never healthy", () => {
    const f = cardFacts({ kind: "snapshot", row: snapshot }, NOW);
    expect(labels(f.stats)).toEqual(["Size", "Files", "Took"]);
    expect(f.stats[2].value).toBe("4s");
    expect(f.meta).toContain("pinned");
    const odd = cardFacts(
      { kind: "snapshot", row: { ...snapshot, phase: { unknown: { raw: "Archiving" } } } },
      NOW,
    );
    expect(odd.lamp).toMatchObject({ key: "unknown", word: "Archiving" });
  });

  it("snapshot: a run whose end precedes its start (clock skew) took the na absence", () => {
    const f = cardFacts(
      { kind: "snapshot", row: { ...snapshot, endTime: "2026-10-08T10:59:59Z" } },
      NOW,
    );
    expect(f.stats[2].value).toEqual({ absent: "na" });
  });

  it("snapshot: a fractional run rounds to the nearest second, as the drawer does", () => {
    const f = cardFacts(
      { kind: "snapshot", row: { ...snapshot, endTime: "2026-10-08T11:00:59.600Z" } },
      NOW,
    );
    expect(f.stats[2].value).toBe("1m");
  });

  it("restore: restored, files, took", () => {
    const f = cardFacts({ kind: "restore", row: restore }, NOW);
    expect(labels(f.stats)).toEqual(["Restored", "Files", "Took"]);
    expect(f.stats[2].value).toBe("16s");
    expect(f.meta).toContain("app-data-restored");
  });

  it("restore: a skewed run took the na absence", () => {
    const f = cardFacts(
      { kind: "restore", row: { ...restore, endTime: "2026-10-08T10:00:00Z" } },
      NOW,
    );
    expect(f.stats[2].value).toEqual({ absent: "na" });
  });

  it("schedule: an active schedule wears the healthy pill reading Active", () => {
    const f = cardFacts({ kind: "snapshotSchedule", row: schedule }, NOW);
    expect(f.lamp).toMatchObject({ key: "healthy", word: "Active" });
  });

  it("maintenance: a full track that never ran is loud; failures make the pill", () => {
    const f = cardFacts({ kind: "maintenance", row: maintenance }, NOW);
    expect(labels(f.stats)).toEqual(["Quick", "Full", "Reclaimed"]);
    expect(f.stats[1].value).toEqual({ absent: "loud", text: "never run" });
    expect(f.lamp).toMatchObject({ key: "failed", word: "2 failed runs" });
  });

  it("replications: what was copied, per kind", () => {
    expect(labels(cardFacts({ kind: "repositoryReplication", row: repoRepl }, NOW).stats)).toEqual([
      "Last replicated",
      "Copied",
      "Blobs",
    ]);
    expect(labels(cardFacts({ kind: "snapshotReplication", row: snapRepl }, NOW).stats)).toEqual([
      "Copied",
      "Already there",
      "Failed",
    ]);
  });
});

// #689: the pill a card shows must take "suspended" from the object's own
// `spec.suspend` (the row's `suspended`) and from nothing else — a stale
// `phase: "suspended"` on a resumed replication once made a running copy read
// "State: Suspended". Every suspendable kind, both polarities.
describe("cardFacts — suspension comes from spec.suspend for every suspendable kind", () => {
  const cards = (suspended: boolean) =>
    [
      {
        kind: "repository",
        row: { ...repo, health: suspended ? "suspended" : "healthy", suspended },
      },
      { kind: "snapshotPolicy", row: { ...policy, suspended } },
      { kind: "snapshotSchedule", row: { ...schedule, suspended } },
      // A replication whose phase still SAYS suspended: only the spec decides.
      { kind: "repositoryReplication", row: { ...repoRepl, phase: "suspended", suspended } },
      { kind: "snapshotReplication", row: { ...snapRepl, phase: "suspended", suspended } },
    ] as const;

  it("suspend: true reads Suspended on every kind", () => {
    for (const card of cards(true)) {
      expect(cardFacts(card, NOW).lamp, card.kind).toMatchObject({
        key: "suspended",
        word: "Suspended",
      });
    }
  });

  it("suspend: false never reads Suspended, even over a stale suspended phase", () => {
    for (const card of cards(false)) {
      const lamp = cardFacts(card, NOW).lamp;
      expect(lamp.key, card.kind).not.toBe("suspended");
      expect(lamp.word, card.kind).not.toBe("Suspended");
    }
  });
});

describe("cardFacts — snapshot origin", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("snapshot card renders an unknown origin through unknownVariant", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const f = cardFacts(
      { kind: "snapshot", row: { ...snapshot, origin: "cloned" as OriginView } },
      NOW,
    );
    expect(f.meta.startsWith("cloned")).toBe(true);
    expect(f.meta.startsWith("Cloned")).toBe(false);
    expect(warn).toHaveBeenCalled();
  });

  it("renders a known origin in its label and omits a null one", () => {
    expect(
      cardFacts({ kind: "snapshot", row: { ...snapshot, origin: "scheduled" } }, NOW).meta,
    ).toMatch(/^Scheduled/);
    const none = cardFacts({ kind: "snapshot", row: { ...snapshot, origin: null } }, NOW);
    expect(none.meta).toBe("pinned");
  });
});
