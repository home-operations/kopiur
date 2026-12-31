import { describe, expect, it } from "vitest";

import type {
  KindTally,
  ObjectKind,
  OverviewView,
  PolicyRow,
  RestoreRow,
  ScheduleRow,
  SnapshotRow,
} from "../api/types";
import { attention } from "./attention";

const NOW = new Date("2026-09-08T12:00:00Z");
const RECENT = "2026-09-08T11:00:00Z";
const OLD = "2026-09-01T11:00:00Z";

const policy = (name: string, over: Partial<PolicyRow> = {}): PolicyRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  repositories: ["Repository/media/nas"],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastSuccessfulSnapshot: RECENT,
  lastVerified: RECENT,
  ...over,
});

const schedule = (name: string, over: Partial<ScheduleRow> = {}): ScheduleRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  policy: "photos",
  cron: "0 2 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
  ...over,
});

const snapshot = (name: string, over: Partial<SnapshotRow> = {}): SnapshotRow => ({
  namespace: "media",
  name,
  phase: "failed",
  pinned: false,
  startTime: RECENT,
  ...over,
});

const restore = (name: string, over: Partial<RestoreRow> = {}): RestoreRow => ({
  namespace: "media",
  name,
  phase: "failed",
  targetKind: "Pvc",
  claims: [],
  endTime: RECENT,
  ...over,
});

const tally = (kind: ObjectKind, failed: number, extra: Partial<KindTally> = {}): KindTally => ({
  kind,
  total: failed,
  byHealth: failed > 0 ? [{ health: "failed", count: failed }] : [],
  notVisible: 0,
  refused: false,
  ...extra,
});

const overview = (...kinds: KindTally[]): OverviewView => ({
  kinds,
  snapshotWindowHours: 24,
  generatedAt: NOW.toISOString(),
});

const rows = (result: ReturnType<typeof attention>) =>
  result.items.map((i) => [i.target.kind, i.target.name, i.health, i.state]);

describe("attention — a policy the server calls blocked", () => {
  it("gives a policy with a missing repository a failed row that names it", () => {
    const result = attention({
      policies: [
        policy("orphaned", {
          health: "failed",
          missingRepositories: ["Repository/media/nas"],
          lastSuccessfulSnapshot: null,
        }),
      ],
    });
    expect(rows(result)).toEqual([["snapshotPolicy", "orphaned", "failed", "Repository missing"]]);
    expect(result.items[0]?.problems).toEqual([
      {
        what: "Repository/media/nas does not exist, so this policy cannot back up into it.",
        fix: "Create it, or point spec.repositories at a repository that exists.",
      },
    ]);
  });

  it("is degraded while only some of its repositories are missing", () => {
    const result = attention({
      policies: [
        policy("fan", {
          health: "degraded",
          repositories: ["Repository/media/nas", "ClusterRepository/shared"],
          missingRepositories: ["ClusterRepository/shared"],
        }),
      ],
    });
    expect(rows(result)).toEqual([["snapshotPolicy", "fan", "degraded", "Repository missing"]]);
  });

  it("follows a failed health to the failed run, once, with the run's reason", () => {
    const result = attention({
      policies: [
        policy("broken", {
          health: "failed",
          lastRunSucceeded: false,
          lastRunFailure: "1 of 1 cell(s) failed. Fix: inspect the Job",
          lastRunFailedAt: RECENT,
          lastSuccessfulSnapshot: null,
        }),
      ],
    });
    expect(rows(result)).toEqual([["snapshotPolicy", "broken", "failed", "Run failed"]]);
    expect(result.items[0]?.problems).toEqual([
      { what: "1 of 1 cell(s) failed.", fix: "inspect the Job" },
    ]);
  });

  it("gives a policy that is failed for a reason the row does not carry a row all the same", () => {
    const result = attention({ policies: [policy("held", { health: "failed" })] });
    expect(rows(result)).toEqual([["snapshotPolicy", "held", "failed", "Blocked"]]);
  });

  it("makes no row for a repository the caller merely may not see", () => {
    const result = attention({
      policies: [
        policy("shared", { health: "unknown", notVisibleRepositories: ["Repository/media/nas"] }),
      ],
    });
    expect(result.items).toEqual([]);
  });

  it("no longer nags about a policy never verified: the row cannot prove it was asked for", () => {
    expect(attention({ policies: [policy("fine", { lastVerified: null })] }).items).toEqual([]);
  });
});

describe("attention — a gated schedule", () => {
  const gate = {
    condition: "Ready",
    reason: "PolicyNotFound",
    severity: "error" as const,
    message: "SnapshotPolicy photos does not exist. Fix: create it",
  };

  it("is a failed row with the gate's message and fix", () => {
    const result = attention({
      schedules: [schedule("nightly", { gates: [gate], failingSince: RECENT })],
    });
    expect(rows(result)).toEqual([["snapshotSchedule", "nightly", "failed", "Blocked"]]);
    expect(result.items[0]?.problems).toEqual([
      { what: "SnapshotPolicy photos does not exist.", fix: "create it" },
    ]);
    expect(result.items[0]?.at).toBe(RECENT);
  });

  it("leaves a suspended one alone", () => {
    expect(
      attention({ schedules: [schedule("nightly", { gates: [gate], suspended: true })] }).items,
    ).toEqual([]);
  });
});

describe("attention — failed snapshots and restores the overview counts", () => {
  it("gives each a row", () => {
    const result = attention({
      now: NOW,
      overview: overview(tally("snapshot", 1), tally("restore", 1)),
      snapshots: [snapshot("bad"), snapshot("fine", { phase: "succeeded" })],
      restores: [restore("lost"), restore("done", { phase: "completed" })],
    });
    expect(rows(result)).toEqual([
      ["snapshot", "bad", "failed", "Failed"],
      ["restore", "lost", "failed", "Failed"],
    ]);
    expect(result.unlisted).toEqual([]);
  });

  it("leaves out a failure older than the overview's window, as the overview does", () => {
    const result = attention({
      now: NOW,
      overview: overview(tally("snapshot", 0), tally("restore", 0)),
      snapshots: [snapshot("ancient", { startTime: OLD })],
      restores: [restore("ancient", { endTime: OLD })],
    });
    expect(result.items).toEqual([]);
  });

  it("keeps the doctor's account of one it already named", () => {
    const result = attention({
      now: NOW,
      overview: overview(tally("snapshot", 1)),
      snapshots: [snapshot("bad")],
      checks: [
        {
          check: "recent-failures",
          title: "no recent failures",
          outcome: "Fail",
          scope: "namespace",
          objects: [
            { kind: "snapshot", namespace: "media", name: "bad", failing: true, message: "why" },
          ],
          otherObjects: [],
          denied: [],
        },
      ],
    });
    expect(result.items).toHaveLength(1);
    expect(result.items[0]?.problems).toEqual([{ what: "why" }]);
  });
});

describe("attention — the verdict is never red without a row", () => {
  it("says how many failed objects of a kind no read here could name", () => {
    const result = attention({
      now: NOW,
      overview: overview(tally("snapshot", 3), tally("maintenance", 1), tally("repository", 2)),
      snapshots: [snapshot("bad")],
    });
    expect(result.unlisted).toEqual([
      { kind: "snapshot", count: 2 },
      { kind: "maintenance", count: 1 },
    ]);
  });

  it("counts a refused kind as nothing: its zero was never read", () => {
    const result = attention({
      now: NOW,
      overview: overview(tally("snapshot", 0, { refused: true })),
    });
    expect(result.unlisted).toEqual([]);
  });

  it("keeps a stalled object it cannot place as a line, never dropping it", () => {
    const result = attention({
      stalled: [{ kind: "Gizmo", object: "media/x", message: "stuck. Fix: poke it", since: null }],
    });
    expect(result.items).toEqual([]);
    expect(result.unplaced).toEqual([
      { kind: "Gizmo", object: "media/x", what: "stuck.", fix: "poke it" },
    ]);
  });
});
