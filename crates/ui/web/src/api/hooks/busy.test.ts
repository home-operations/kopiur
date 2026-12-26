import { describe, expect, it } from "vitest";

import type {
  MaintenanceRow,
  ManualRunView,
  PolicyRow,
  ReplicationsView,
  RestorePhaseView,
  RestoreRow,
  SnapshotDetail,
  SnapshotPhaseView,
  SnapshotRow,
} from "../types";
import {
  maintenanceBusy,
  overviewBusy,
  policyBusy,
  replicationsBusy,
  restoreBusy,
  snapshotBusy,
  snapshotDetailBusy,
  statusBusy,
} from "./busy";

const snapshot = (phase: SnapshotPhaseView | null): SnapshotRow => ({
  namespace: "media",
  name: "s",
  phase,
  pinned: false,
});
const restore = (phase: RestorePhaseView | null): RestoreRow => ({
  namespace: "media",
  name: "r",
  phase,
  targetKind: "pvcRef",
  claims: [],
});

describe("what counts as something running", () => {
  it.each(["pending", "running", "deleting"] as const)("a %s snapshot is", (phase) => {
    expect(snapshotBusy(snapshot(phase))).toBe(true);
  });

  it.each(["succeeded", "failed", "discovered", "unchanged", null] as const)(
    "a %s snapshot is not",
    (phase) => {
      expect(snapshotBusy(snapshot(phase))).toBe(false);
    },
  );

  it("an unrecognised phase is not: it may never end, and must not poll at 5s for ever", () => {
    expect(snapshotBusy(snapshot({ unknown: { raw: "Compacting" } }))).toBe(false);
  });

  it("a restore is until it completes or fails", () => {
    expect(
      ["pending", "resolving", "restoring"].map((p) => restoreBusy(restore(p as never))),
    ).toEqual([true, true, true]);
    expect(restoreBusy(restore("completed"))).toBe(false);
    expect(restoreBusy(restore("failed"))).toBe(false);
  });

  it("a replication is only while it replicates; pending is waiting for its cron", () => {
    const view = (phase: "pending" | "replicating"): ReplicationsView => ({
      repository: [
        { namespace: "m", name: "r", source: "s", cron: "* * * * *", suspended: false, phase },
      ],
      snapshot: [],
    });
    expect(replicationsBusy(view("replicating"))).toBe(true);
    expect(replicationsBusy(view("pending"))).toBe(false);
  });

  it("a maintenance is while a manual run was asked for and has not completed", () => {
    const row = (manualRun: ManualRunView | null): MaintenanceRow => ({
      namespace: "m",
      name: "x",
      repository: "Repository/m/nas",
      managedByRepository: true,
      quick: { consecutiveFailures: 0 },
      full: { consecutiveFailures: 0 },
      readinessMode: "reconciled",
      manualRun,
    });
    expect(maintenanceBusy(row(null))).toBe(false);
    expect(maintenanceBusy(row({ requestedAt: "2026-10-08T02:00:00Z", phase: "Running" }))).toBe(
      true,
    );
    expect(
      maintenanceBusy(
        row({ requestedAt: "2026-10-08T02:00:00Z", completedAt: "2026-10-08T02:01:00Z" }),
      ),
    ).toBe(false);
  });

  it("a policy is while a trigger it was handed is pending or running", () => {
    const row = (phase: "pending" | "running" | "succeeded"): PolicyRow => ({
      namespace: "m",
      name: "p",
      repositories: [],
      missingRepositories: [],
      notVisibleRepositories: [],
      health: "healthy",
      multiRepo: false,
      suspended: false,
      readinessMode: "reconciled",
      trigger: { inForce: true, phase, snapshots: [] },
    });
    expect(policyBusy(row("pending"))).toBe(true);
    expect(policyBusy(row("running"))).toBe(true);
    expect(policyBusy(row("succeeded"))).toBe(false);
  });

  it("the status report is while it counts work in flight", () => {
    const report = (snapshots: number, restores: number) => ({
      now: "2026-10-08T02:00:00Z",
      report: { inFlight: { snapshots, restores } },
    });
    expect(statusBusy(report(2, 0))).toBeTruthy();
    expect(statusBusy(report(0, 1))).toBeTruthy();
    expect(statusBusy(report(0, 0))).toBe(false);
    // A report this bundle cannot read says nothing is running, not everything.
    expect(statusBusy({ now: "", report: null })).toBe(false);
  });

  it("the overview is while a snapshot or a restore is pending", () => {
    const view = (kind: "snapshot" | "repository", count: number) => ({
      kinds: [
        {
          kind,
          total: 4,
          byHealth: [{ health: "pending" as const, count }],
          notVisible: 0,
          refused: false,
        },
      ],
      snapshotWindowHours: 24,
      generatedAt: "",
    });
    expect(overviewBusy(view("snapshot", 1))).toBeTruthy();
    expect(overviewBusy(view("snapshot", 0))).toBe(false);
    // A repository can sit Pending for good; that is not work in flight.
    expect(overviewBusy(view("repository", 1))).toBe(false);
  });

  it("a snapshot held by a gate is not: nothing will move until someone acts", () => {
    const held = {
      row: snapshot("pending"),
      sources: [],
      lineage: { copies: [] },
      logTail: [],
      conditions: [],
      gates: [{ gate: "privileged-mover", severity: "blocking", message: "held" }],
      browsable: false,
    } as unknown as SnapshotDetail;
    expect(snapshotDetailBusy(held)).toBe(false);
    expect(snapshotDetailBusy({ ...held, gates: [] })).toBe(true);
  });

  it("the status report and the overview name the work, so a parked count can be told from a moving one", () => {
    const report = (snapshots: number) => ({
      now: "",
      report: { inFlight: { snapshots, restores: 1 } },
    });
    expect(statusBusy(report(2))).toBe(statusBusy({ ...report(2), now: "later" }));
    expect(statusBusy(report(2))).not.toBe(statusBusy(report(1)));
    expect(typeof statusBusy(report(2))).toBe("string");
  });
});
