import { describe, expect, it } from "vitest";

import type { ScheduleRow } from "../api/types";
import { scheduleState, scheduleStateLamp, scheduleSummary } from "./schedule";

const row = (over: Partial<ScheduleRow>): ScheduleRow => ({
  readinessMode: "reconciled",
  namespace: "media",
  name: "nightly",
  policy: "photos",
  cron: "0 2 * * *",
  suspended: false,
  gates: [],
  consecutiveFailures: 0,
  ...over,
});

describe("scheduleState", () => {
  it("is suspended first, even over a failure run", () => {
    expect(scheduleState(row({ suspended: true, consecutiveFailures: 3 }))).toEqual({
      kind: "suspended",
      failures: 3,
    });
  });

  it("is failing with the failure count when not suspended", () => {
    expect(scheduleState(row({ suspended: false, consecutiveFailures: 2 }))).toEqual({
      kind: "failing",
      failures: 2,
    });
  });

  it("is active with no failures", () => {
    expect(scheduleState(row({ suspended: false, consecutiveFailures: 0 }))).toEqual({
      kind: "active",
      failures: 0,
    });
  });
});

describe("scheduleStateLamp", () => {
  it("lights the suspended lamp, a loud count, or the healthy pill reading Active", () => {
    expect(scheduleStateLamp({ kind: "suspended", failures: 0 })).toMatchObject({
      key: "suspended",
    });
    expect(scheduleStateLamp({ kind: "failing", failures: 1 })).toMatchObject({
      key: "failed",
      word: "1 failed run",
    });
    expect(scheduleStateLamp({ kind: "failing", failures: 2 })).toMatchObject({
      word: "2 failed runs",
    });
    expect(scheduleStateLamp({ kind: "active", failures: 0 })).toMatchObject({
      key: "healthy",
      word: "Active",
    });
  });
});

describe("scheduleSummary", () => {
  it("follows scheduleState's precedence: suspended wins over a failure run", () => {
    expect(scheduleSummary(row({ suspended: true, consecutiveFailures: 3 }))).toBe(
      "Suspended — 0 2 * * * is not being evaluated.",
    );
  });

  it("counts a failure run, singular and plural", () => {
    expect(scheduleSummary(row({ consecutiveFailures: 1 }))).toBe(
      "1 run has failed since the last success.",
    );
    expect(scheduleSummary(row({ consecutiveFailures: 2 }))).toBe(
      "2 runs have failed since the last success.",
    );
  });

  it("says what an active schedule fires on, timezone included", () => {
    expect(scheduleSummary(row({ timezone: "Europe/Oslo" }))).toBe(
      "Firing on 0 2 * * * (Europe/Oslo).",
    );
  });
});

describe("a gated schedule", () => {
  const gate = {
    condition: "Ready",
    reason: "PolicyNotFound",
    severity: "error" as const,
    message: "SnapshotPolicy `photos` does not exist.",
  };

  it("reads as failed with the gate's message", () => {
    const state = scheduleState(row({ gates: [gate] }));
    expect(state).toMatchObject({ kind: "gated", gate });
    expect(scheduleStateLamp(state)).toMatchObject({ key: "failed", word: "Blocked" });
    expect(scheduleSummary(row({ gates: [gate] }))).toBe(
      "Blocked — SnapshotPolicy `photos` does not exist.",
    );
  });

  it("is failed even when the gate is only a warning: it still stops the schedule firing", () => {
    const state = scheduleState(row({ gates: [{ ...gate, severity: "warning" }] }));
    expect(scheduleStateLamp(state)).toMatchObject({ key: "failed" });
  });

  it("leads with the error gate when there are several", () => {
    const warning = { ...gate, severity: "warning" as const, reason: "Other", message: "other" };
    expect(scheduleState(row({ gates: [warning, gate] }))).toMatchObject({ gate });
  });

  it("stays suspended while suspended, and outranks a failure run", () => {
    expect(scheduleState(row({ suspended: true, gates: [gate] })).kind).toBe("suspended");
    expect(scheduleState(row({ consecutiveFailures: 2, gates: [gate] })).kind).toBe("gated");
  });
});
