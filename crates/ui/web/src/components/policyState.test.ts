import { describe, expect, it } from "vitest";

import type { PolicyRow } from "../api/types";
import { policyState, policyStateLamp, policyStateNote, policyVerdict } from "./policy";

function row(overrides: Partial<PolicyRow> = {}): PolicyRow {
  return {
    readinessMode: "reconciled",
    namespace: "media",
    name: "nightly",
    repositories: ["Repository/media/nas"],
    missingRepositories: [],
    notVisibleRepositories: [],
    health: "healthy",
    multiRepo: false,
    suspended: false,
    lastSuccessfulSnapshot: "2026-09-09T02:04:00Z",
    lastVerified: null,
    activeSnapshotCount: 42,
    ...overrides,
  };
}

const lamp = (overrides: Partial<PolicyRow>) => policyStateLamp(policyState(row(overrides)));

describe("policyState", () => {
  it("is failed, naming the repository, when none of its repositories exist", () => {
    const state = policyState(
      row({ health: "failed", missingRepositories: ["Repository/media/nas"] }),
    );
    expect(state).toEqual({ kind: "missing", health: "failed", missing: ["Repository/media/nas"] });
    expect(policyStateLamp(state)).toMatchObject({ key: "failed", word: "Repository missing" });
    expect(policyStateNote(state)).toBe(
      "Repository/media/nas does not exist, so this policy cannot back up into it.",
    );
  });

  it("is degraded while only some of its repositories exist", () => {
    const state = policyState(
      row({
        health: "degraded",
        repositories: ["Repository/media/nas", "ClusterRepository/shared"],
        missingRepositories: ["ClusterRepository/shared"],
      }),
    );
    expect(policyStateLamp(state)).toMatchObject({ key: "degraded", word: "Repository missing" });
  });

  it("names every missing repository", () => {
    const state = policyState(
      row({ health: "failed", missingRepositories: ["Repository/media/a", "Repository/media/b"] }),
    );
    expect(policyStateNote(state)).toBe(
      "Repository/media/a and Repository/media/b do not exist, so this policy cannot back up into them.",
    );
  });

  it("is failed with the run's own reason when the last run failed", () => {
    const state = policyState(
      row({ health: "failed", lastRunSucceeded: false, lastRunFailure: "1 of 1 cell(s) failed." }),
    );
    expect(policyStateLamp(state)).toMatchObject({ key: "failed", word: "Run failed" });
    expect(policyStateNote(state)).toBe("1 of 1 cell(s) failed.");
  });

  it("is failed as blocked when the server says failed and no repository is missing", () => {
    expect(lamp({ health: "failed" })).toMatchObject({ key: "failed", word: "Blocked" });
  });

  it("is neutral, never failed or healthy, for a repository the caller may not see", () => {
    const state = policyState(
      row({ health: "unknown", notVisibleRepositories: ["ClusterRepository/shared"] }),
    );
    expect(policyStateLamp(state)).toMatchObject({ key: "unknown", word: "Not visible to you" });
    expect(policyStateNote(state)).toBe(
      "You may not list ClusterRepository/shared, so whether it exists is not known.",
    );
  });

  it("puts a missing repository ahead of one that is only not visible", () => {
    expect(
      lamp({
        health: "failed",
        missingRepositories: ["Repository/media/nas"],
        notVisibleRepositories: ["ClusterRepository/shared"],
      }),
    ).toMatchObject({ key: "failed" });
  });

  it("is suspended before anything else", () => {
    expect(
      lamp({ suspended: true, health: "failed", missingRepositories: ["Repository/media/nas"] }),
    ).toMatchObject({ key: "suspended" });
  });

  it("never reads Active when it has never succeeded", () => {
    expect(lamp({ lastSuccessfulSnapshot: null })).toMatchObject({
      key: "degraded",
      word: "Never succeeded",
    });
  });

  it("shows a health it has no fact for as the server's word, never as Active", () => {
    expect(lamp({ health: "degraded" })).toMatchObject({ key: "degraded", word: "Degraded" });
    expect(lamp({ health: "unknown" })).toMatchObject({ key: "unknown", word: "Unknown" });
  });

  it("is Active when healthy with a success to its name", () => {
    expect(lamp({})).toMatchObject({ key: "healthy", word: "Active" });
    expect(policyStateNote(policyState(row()))).toBeNull();
  });
});

describe("policyVerdict with a blocked policy", () => {
  it("leads with the missing repository", () => {
    const verdict = policyVerdict(
      row({
        health: "failed",
        missingRepositories: ["Repository/media/nas"],
        lastSuccessfulSnapshot: null,
      }),
    );
    expect(verdict.text).toMatch(/^Repository\/media\/nas does not exist/);
  });
});
