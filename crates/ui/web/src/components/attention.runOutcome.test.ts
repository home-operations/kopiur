import { describe, expect, it } from "vitest";

import type { MaintenanceRow, PolicyRow, ScheduleRow, TriggerView } from "../api/types";
import { attention } from "./attention";

/**
 * The overview's run-outcome rules: a failed last run and a failed trigger the
 * spec still asks for each make a row; a run that never completed, and a
 * failed trigger that is history, do not.
 */

const NOW = "2026-09-08T12:00:00Z";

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
  lastSuccessfulSnapshot: NOW,
  lastVerified: NOW,
  ...over,
});

const schedule = (name: string, over: Partial<ScheduleRow> = {}): ScheduleRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  cron: "0 3 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
  ...over,
});

const maintenance = (name: string, over: Partial<MaintenanceRow> = {}): MaintenanceRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name,
  repository: "Repository/media/nas",
  managedByRepository: true,
  quick: { consecutiveFailures: 0 },
  full: { consecutiveFailures: 0 },
  ...over,
});

const trigger = (over: Partial<TriggerView> = {}): TriggerView => ({
  requested: "deploy-42",
  observed: "deploy-42",
  inForce: true,
  phase: "failed",
  snapshots: [],
  ...over,
});

describe("attention — last run", () => {
  it("flags a failed last run on each kind with the operator's message", () => {
    const result = attention({
      policies: [
        policy("photos", { lastRunSucceeded: false, lastRunFailure: "cell nas: snapshot failed" }),
      ],
      schedules: [
        schedule("nightly", {
          lastRunSucceeded: false,
          lastRunFailure: "Snapshot nightly-3 failed",
          failingSince: NOW,
        }),
      ],
      maintenance: [
        maintenance("nas-maintenance", {
          lastRunSucceeded: false,
          lastRunFailure: "full maintenance failed: lock held",
        }),
      ],
    });
    expect(
      result.items.map((i) => [i.target.kind, i.health, i.state, i.problems.map((p) => p.what)]),
    ).toEqual([
      ["snapshotSchedule", "failed", "Run failed", ["Snapshot nightly-3 failed"]],
      ["maintenance", "failed", "Run failed", ["full maintenance failed: lock held"]],
      ["snapshotPolicy", "failed", "Run failed", ["cell nas: snapshot failed"]],
    ]);
    expect(result.items[0]?.at).toBe(NOW);
  });

  it("puts the operator's own Fix on the fix plate", () => {
    const result = attention({
      policies: [
        policy("photos", {
          lastRunSucceeded: false,
          lastRunFailure: "source PVC missing. Fix: recreate the PVC",
        }),
      ],
    });
    expect(result.items[0]?.problems).toEqual([
      { what: "source PVC missing.", fix: "recreate the PVC" },
    ]);
  });

  it("says so when a failed run came with no message", () => {
    const result = attention({ schedules: [schedule("nightly", { lastRunSucceeded: false })] });
    expect(result.items[0]?.problems).toEqual([
      { what: "The last run failed; the operator did not say why." },
    ]);
  });

  it("stays quiet for a succeeded run and for one that never completed", () => {
    const result = attention({
      policies: [
        policy("ok", { lastRunSucceeded: true }),
        policy("new", { lastRunSucceeded: null }),
        policy("old-operator"),
      ],
      schedules: [
        schedule("ok", { lastRunSucceeded: true }),
        schedule("new", { lastRunSucceeded: null }),
      ],
      maintenance: [
        maintenance("ok", { lastRunSucceeded: true }),
        maintenance("new", { lastRunSucceeded: null }),
      ],
    });
    expect(result.items).toEqual([]);
  });

  it("keeps the failure streak beside the message on one schedule row", () => {
    const result = attention({
      schedules: [
        schedule("nightly", {
          consecutiveFailures: 2,
          lastRunSucceeded: false,
          lastRunFailure: "Snapshot nightly-3 failed",
        }),
      ],
    });
    expect(result.items).toHaveLength(1);
    expect(result.items[0]?.state).toBe("Run failed");
    expect(result.items[0]?.problems.map((p) => p.what)).toEqual([
      "Snapshot nightly-3 failed",
      "2 runs in a row failed.",
    ]);
  });

  it("leaves a suspended policy or schedule alone: suspend wins over the run outcome", () => {
    const result = attention({
      policies: [policy("held", { suspended: true, lastRunSucceeded: false, trigger: trigger() })],
      schedules: [schedule("held", { suspended: true, lastRunSucceeded: false })],
    });
    expect(result.items).toEqual([]);
  });

  it("lets the doctor's run-outcomes account win, under its own state word", () => {
    const result = attention({
      policies: [policy("photos", { lastRunSucceeded: false, lastRunFailure: "list row" })],
      checks: [
        {
          check: "run-outcomes",
          title: "latest runs succeeded",
          outcome: "Fail",
          scope: "namespace",
          what: "latest runs failed",
          why: null,
          fix: "the check's general fix",
          otherObjects: [],
          denied: [],
          objects: [
            {
              kind: "snapshotPolicy",
              namespace: "media",
              name: "photos",
              failing: true,
              message: "the doctor's account",
              fix: "describe it",
            },
          ],
        },
      ],
    });
    expect(result.items).toHaveLength(1);
    expect(result.items[0]?.state).toBe("Run failed");
    expect(result.items[0]?.problems).toEqual([
      { what: "the doctor's account", fix: "describe it" },
    ]);
  });
});

describe("attention — manual trigger", () => {
  it("flags a failed trigger the spec still asks for, with the retry on the fix plate", () => {
    const result = attention({
      policies: [
        policy("photos", { trigger: trigger({ reason: "SnapshotFailed", completedAt: NOW }) }),
      ],
    });
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toMatchObject({
      target: { kind: "snapshotPolicy", namespace: "media", name: "photos" },
      health: "failed",
      state: "Trigger failed",
      at: NOW,
      problems: [
        {
          what: "Manual trigger deploy-42 failed: SnapshotFailed",
          fix: "Change spec.trigger.manual to retry.",
        },
      ],
    });
  });

  it("does not flag a failed trigger that is no longer in force", () => {
    const result = attention({
      policies: [
        policy("removed", { trigger: trigger({ inForce: false, requested: null }) }),
        policy("superseded", { trigger: trigger({ inForce: false, requested: "deploy-43" }) }),
      ],
    });
    expect(result.items).toEqual([]);
  });

  it("does not flag a trigger in any other phase, or one in a phase it cannot read", () => {
    const result = attention({
      policies: [
        policy("pending", { trigger: trigger({ phase: "pending" }) }),
        policy("running", { trigger: trigger({ phase: "running" }) }),
        policy("done", { trigger: trigger({ phase: "succeeded" }) }),
        policy("newer", { trigger: trigger({ phase: { unknown: { raw: "Queued" } } }) }),
        policy("unrecorded", { trigger: trigger({ phase: null }) }),
        policy("none", { trigger: null }),
      ],
    });
    expect(result.items).toEqual([]);
  });

  it("lists a failed run and a failed trigger as two problems on one policy row", () => {
    const result = attention({
      policies: [
        policy("photos", {
          lastRunSucceeded: false,
          lastRunFailure: "cell nas: snapshot failed",
          trigger: trigger(),
        }),
      ],
    });
    expect(result.items).toHaveLength(1);
    expect(result.items[0]?.problems.map((p) => p.what)).toEqual([
      "cell nas: snapshot failed",
      "Manual trigger deploy-42 failed; the operator recorded no reason.",
    ]);
  });
});
