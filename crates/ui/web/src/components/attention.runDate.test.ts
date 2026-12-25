import { describe, expect, it } from "vitest";

import type { MaintenanceRow, PolicyRow, ScheduleRow } from "../api/types";
import { attention } from "./attention";

/**
 * #871 D13(c): under the default `readiness.mode: Reconciled` a failed run
 * never moves `Ready`, so `failingSince` stays empty — a "Run failed" row is
 * dated by when `LastRunSucceeded` turned False (`lastRunFailedAt`), and
 * falls back to `failingSince` only when that is absent.
 */

const FAILED_AT = "2026-09-08T03:05:00Z";
const STALLED_AT = "2026-09-08T09:00:00Z";

const policy: PolicyRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "photos",
  repositories: ["Repository/media/nas"],
  missingRepositories: [],
  notVisibleRepositories: [],
  health: "healthy",
  multiRepo: false,
  suspended: false,
  lastRunSucceeded: false,
  lastRunFailure: "cell failed",
  lastRunFailedAt: FAILED_AT,
};

const schedule: ScheduleRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "nightly",
  cron: "0 3 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
  lastRunSucceeded: false,
  lastRunFailedAt: FAILED_AT,
};

const maintenance: MaintenanceRow = {
  readinessMode: "reconciled",
  namespace: "media",
  name: "nas",
  repository: "Repository/media/nas",
  managedByRepository: true,
  quick: { consecutiveFailures: 0 },
  full: { consecutiveFailures: 0 },
  lastRunSucceeded: false,
  lastRunFailedAt: FAILED_AT,
};

describe("attention — when a run failed", () => {
  it("dates a Run failed row by the LastRunSucceeded transition on every kind", () => {
    const result = attention({
      policies: [policy],
      schedules: [schedule],
      maintenance: [maintenance],
    });
    expect(result.items.map((i) => [i.target.kind, i.state, i.at])).toEqual([
      ["snapshotSchedule", "Run failed", FAILED_AT],
      ["maintenance", "Run failed", FAILED_AT],
      ["snapshotPolicy", "Run failed", FAILED_AT],
    ]);
  });

  it("prefers the run's own date over failingSince, and falls back to it", () => {
    const both = attention({
      schedules: [{ ...schedule, failingSince: STALLED_AT }],
    });
    expect(both.items[0]?.at).toBe(FAILED_AT);
    const fallback = attention({
      schedules: [{ ...schedule, lastRunFailedAt: null, failingSince: STALLED_AT }],
    });
    expect(fallback.items[0]?.at).toBe(STALLED_AT);
  });
});
