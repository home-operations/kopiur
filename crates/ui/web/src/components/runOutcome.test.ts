import { describe, expect, it, vi } from "vitest";

import type { TriggerView } from "../api/types";
import {
  NO_COMPLETED_RUN,
  NO_VERDICT_YET,
  maintenanceRunStarted,
  trackStarted,
  NO_FAILURE_MESSAGE,
  lastRun,
  lastRunFailure,
  lastRunLamp,
  lastRunSortKey,
  lastRunWord,
  readinessGated,
  readinessText,
  trackOutcomeWord,
  triggerFailedInForce,
  triggerFailure,
  triggerPhaseLamp,
  triggerStanding,
} from "./runOutcome";
import { healthRank } from "./health";

const trigger = (over: Partial<TriggerView> = {}): TriggerView => ({
  requested: "deploy-42",
  observed: "deploy-42",
  inForce: true,
  phase: "succeeded",
  snapshots: [],
  ...over,
});

describe("lastRun", () => {
  it("reads the condition as three answers, never folding the absent one into either", () => {
    expect(lastRun({ readinessMode: "reconciled", lastRunSucceeded: true })).toBe("succeeded");
    expect(lastRun({ readinessMode: "reconciled", lastRunSucceeded: false })).toBe("failed");
    expect(lastRun({ readinessMode: "reconciled", lastRunSucceeded: null })).toBe("none");
    expect(lastRun({ readinessMode: "reconciled" })).toBe("none");
  });

  it("lights a pill only for a completed run", () => {
    expect(lastRunLamp("succeeded")).toMatchObject({ key: "healthy", word: "Succeeded" });
    expect(lastRunLamp("failed")).toMatchObject({ key: "failed", word: "Failed" });
    expect(lastRunLamp("none")).toBeNull();
    expect(lastRunWord("none")).toBe(NO_COMPLETED_RUN);
    // A run that has a time is a run: only its verdict is missing.
    expect(lastRunWord("none", true)).toBe(NO_VERDICT_YET);
    expect(lastRunWord("succeeded", true)).toBe("Succeeded");
    expect(lastRunWord("failed")).toBe("Failed");
  });

  it("sorts through the shared healthRank: failed, then no run yet, then succeeded", () => {
    expect(lastRunSortKey("failed")).toBe("failed");
    expect(lastRunSortKey("none")).toBe("unknown");
    expect(lastRunSortKey("succeeded")).toBe("healthy");
    const rank = (v: "failed" | "none" | "succeeded") => healthRank(lastRunSortKey(v));
    expect(rank("failed")).toBeLessThan(rank("none"));
    expect(rank("none")).toBeLessThan(rank("succeeded"));
  });

  it("uses the operator's message, and says so when there is none", () => {
    const row = { readinessMode: "reconciled" as const, lastRunSucceeded: false };
    expect(lastRunFailure({ ...row, lastRunFailure: "Snapshot nightly-3 failed" })).toBe(
      "Snapshot nightly-3 failed",
    );
    expect(lastRunFailure({ ...row, lastRunFailure: "" })).toBe(NO_FAILURE_MESSAGE);
    expect(lastRunFailure(row)).toBe(NO_FAILURE_MESSAGE);
  });
});

describe("readiness", () => {
  it("says Ready is gated only under runOutcome", () => {
    expect(readinessGated("runOutcome")).toBe(true);
    expect(readinessGated("reconciled")).toBe(false);
    expect(readinessText("runOutcome")).toContain("Ready gated on backup health");
    expect(readinessText("reconciled")).toContain("Ready once reconciled");
  });

  it("shows a mode it has never seen as the server wrote it, and claims no gating", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const mode = "quorum" as never;
    expect(readinessText(mode)).toBe("quorum");
    expect(readinessGated(mode)).toBe(false);
    warn.mockRestore();
  });
});

describe("trackOutcomeWord", () => {
  it("words each maintenance track outcome, the raw word for one it cannot read", () => {
    expect(trackOutcomeWord("succeeded")).toBe("Succeeded");
    expect(trackOutcomeWord("failed")).toBe("Failed");
    expect(trackOutcomeWord({ unknown: { raw: "Skipped" } })).toBe("Skipped");
    expect(trackOutcomeWord(null)).toBe(NO_COMPLETED_RUN);
    expect(trackOutcomeWord(undefined)).toBe(NO_COMPLETED_RUN);
    expect(trackOutcomeWord(undefined, true)).toBe(NO_VERDICT_YET);
    expect(trackOutcomeWord("failed", true)).toBe("Failed");
  });

  it("knows a maintenance has run from either track's run time", () => {
    const track = { consecutiveFailures: 0 };
    expect(maintenanceRunStarted({ quick: track, full: track })).toBe(false);
    expect(
      maintenanceRunStarted({
        quick: track,
        full: { ...track, lastRunAt: "2026-09-10T09:00:00Z" },
      }),
    ).toBe(true);
    expect(trackStarted({ ...track, lastRunAt: null })).toBe(false);
  });
});

describe("manual trigger", () => {
  it("maps every phase to its pill, and an unreadable one to unknown with its raw word", () => {
    expect(triggerPhaseLamp("pending")).toMatchObject({ key: "pending", word: "Pending" });
    expect(triggerPhaseLamp("running")).toMatchObject({ key: "pending", word: "Running" });
    expect(triggerPhaseLamp("succeeded")).toMatchObject({ key: "healthy", word: "Succeeded" });
    expect(triggerPhaseLamp("failed")).toMatchObject({ key: "failed", word: "Failed" });
    expect(triggerPhaseLamp({ unknown: { raw: "Queued" } })).toMatchObject({
      key: "unknown",
      word: "Queued",
    });
    expect(triggerPhaseLamp(null)).toMatchObject({ key: "unknown", word: "Not recorded" });
  });

  it("needs someone only when it failed and the spec still asks for it", () => {
    expect(triggerFailedInForce(trigger({ phase: "failed" }))).toBe(true);
    expect(triggerFailedInForce(trigger({ phase: "failed", inForce: false }))).toBe(false);
    expect(triggerFailedInForce(trigger({ phase: "running" }))).toBe(false);
    expect(triggerFailedInForce(trigger())).toBe(false);
    expect(triggerFailedInForce(null)).toBe(false);
    expect(triggerFailedInForce(undefined)).toBe(false);
  });

  it("names the token and the operator's reason in the failure", () => {
    expect(triggerFailure(trigger({ phase: "failed", reason: "SnapshotFailed" }))).toBe(
      "Manual trigger deploy-42 failed: SnapshotFailed",
    );
    expect(triggerFailure(trigger({ phase: "failed" }))).toBe(
      "Manual trigger deploy-42 failed; the operator recorded no reason.",
    );
    expect(triggerFailure(trigger({ phase: "failed", requested: null, observed: null }))).toBe(
      "The manual trigger failed; the operator recorded no reason.",
    );
  });

  it("tells in force from removed from superseded", () => {
    expect(triggerStanding(trigger())).toMatch(/^yes/);
    expect(triggerStanding(trigger({ inForce: false, requested: null }))).toMatch(
      /^no — spec\.trigger\.manual was removed/,
    );
    expect(triggerStanding(trigger({ inForce: false, requested: "deploy-43" }))).toMatch(
      /^no — the spec asks for a newer token/,
    );
  });
});
