import { describe, expect, it } from "vitest";

import { type VerdictInputs, overviewVerdict } from "./verdict";

const quiet: VerdictInputs = {
  repositories: { failed: 0, degraded: 0, pending: 0, unknown: 0, suspended: 0, healthy: 3 },
  stalled: 0,
  doctor: { pass: 10, warn: 0, notPermitted: 0, fail: 0, other: 0, total: 10 },
  unavailable: [],
};

describe("overviewVerdict", () => {
  it("is never healthy beside a failed tile: a failed snapshot tally fails the verdict", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [
        {
          kind: "snapshot",
          total: 3,
          byHealth: [
            { health: "failed", count: 1 },
            { health: "healthy", count: 2 },
          ],
          notVisible: 0,
          refused: false,
        },
      ],
    });
    expect(verdict).toMatchObject({
      health: "failed",
      text: "Needs attention: 1 snapshot failed.",
    });
  });

  it("reads an unknown or degraded tally as degraded, named by its kind", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [
        {
          kind: "restore",
          total: 1,
          byHealth: [{ health: "unknown", count: 1 }],
          notVisible: 0,
          refused: false,
        },
        {
          kind: "snapshotPolicy",
          total: 2,
          byHealth: [{ health: "degraded", count: 2 }],
          notVisible: 0,
          refused: false,
        },
      ],
    });
    expect(verdict.health).toBe("degraded");
    expect(verdict.text).toBe("Mostly healthy: 1 restore unknown, 2 policies degraded.");
  });

  it("leaves repositories to the repository list, so they are not counted twice", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [
        {
          kind: "repository",
          total: 3,
          byHealth: [{ health: "failed", count: 3 }],
          notVisible: 0,
          refused: false,
        },
      ],
    });
    expect(verdict.health).toBe("healthy");
  });

  it("is healthy only when every source loaded and nothing is lit", () => {
    const verdict = overviewVerdict(quiet);
    expect(verdict.health).toBe("healthy");
    expect(verdict.text).toBe("All 3 repositories healthy, nothing stalled, no failing checks.");
  });

  it("counts the suspended and pending as not lit but not healthy either", () => {
    const verdict = overviewVerdict({
      ...quiet,
      repositories: { ...quiet.repositories, healthy: 2, suspended: 1, pending: 1 },
    });
    expect(verdict.health).toBe("healthy");
    expect(verdict.text).toBe(
      "2 of 4 repositories healthy (1 pending, 1 suspended), nothing stalled, no failing checks.",
    );
  });

  it("fails loudly on a failed repository, a stalled object or a failing check", () => {
    expect(
      overviewVerdict({ ...quiet, repositories: { ...quiet.repositories, failed: 1 } }),
    ).toMatchObject({
      health: "failed",
      text: "Needs attention: 1 repository failed.",
    });
    expect(overviewVerdict({ ...quiet, stalled: 2 })).toMatchObject({
      health: "failed",
      text: "Needs attention: 2 objects stalled.",
    });
    expect(
      overviewVerdict({
        ...quiet,
        repositories: { ...quiet.repositories, failed: 2, degraded: 1 },
        stalled: 1,
        doctor: { ...quiet.doctor, fail: 1, warn: 2 },
      }),
    ).toMatchObject({
      health: "failed",
      text: "Needs attention: 2 repositories failed, 1 degraded, 1 object stalled, 1 doctor check failing, 2 warning.",
    });
  });

  it("is degraded on a degraded or unknown repository or a doctor warning", () => {
    expect(
      overviewVerdict({ ...quiet, repositories: { ...quiet.repositories, degraded: 1 } }),
    ).toMatchObject({ health: "degraded", text: "Mostly healthy: 1 repository degraded." });
    expect(
      overviewVerdict({ ...quiet, repositories: { ...quiet.repositories, unknown: 1 } }),
    ).toMatchObject({ health: "degraded", text: "Mostly healthy: 1 repository unknown." });
    expect(overviewVerdict({ ...quiet, doctor: { ...quiet.doctor, warn: 3 } })).toMatchObject({
      health: "degraded",
      text: "Mostly healthy: 3 doctor checks warning.",
    });
  });

  it("names a permission gap as one rather than calling the cluster degraded", () => {
    // A read-only viewer on a healthy cluster: the two checks that warned did
    // so because the console asked as them and was refused. "Mostly healthy:
    // 2 doctor checks warning" beside a degraded lamp is a statement about
    // the cluster, and it is not true — and the overview keeps warning detail
    // off the screen, so there is nowhere to discover what it meant.
    const verdict = overviewVerdict({
      ...quiet,
      doctor: { pass: 8, warn: 0, notPermitted: 2, fail: 0, other: 0, total: 10 },
    });
    expect(verdict.health).toBe("unknown");
    expect(verdict.text).toBe(
      "Cannot fully check: 2 doctor checks could not run with your permissions.",
    );
  });

  it("keeps a warning about the cluster distinct from one about the viewer", () => {
    const verdict = overviewVerdict({
      ...quiet,
      doctor: { pass: 7, warn: 1, notPermitted: 2, fail: 0, other: 0, total: 10 },
    });
    expect(verdict.health).toBe("degraded");
    expect(verdict.text).toBe(
      "Mostly healthy: 1 doctor check warning. 2 doctor checks could not run with your permissions.",
    );
  });

  it("says the permission gap alongside a verdict something worse already earned", () => {
    const verdict = overviewVerdict({
      ...quiet,
      stalled: 1,
      doctor: { pass: 8, warn: 0, notPermitted: 1, fail: 0, other: 0, total: 10 },
    });
    expect(verdict.health).toBe("failed");
    expect(verdict.text).toBe(
      "Needs attention: 1 object stalled. 1 doctor check could not run with your permissions.",
    );
  });

  it("never claims healthy while a source is missing", () => {
    // A green verdict over a report that did not load is the lie this
    // screen exists to avoid.
    const verdict = overviewVerdict({ ...quiet, unavailable: ["the status report"] });
    expect(verdict.health).toBe("unknown");
    expect(verdict.text).toBe("Cannot tell: the status report did not load.");
    const two = overviewVerdict({
      ...quiet,
      repositories: { ...quiet.repositories, failed: 1 },
      unavailable: ["the status report", "doctor"],
    });
    // What did load still counts, and it is worse than unknown.
    expect(two.health).toBe("failed");
    expect(two.text).toBe(
      "Needs attention: 1 repository failed. The status report and doctor did not load.",
    );
  });

  it("says when there is nothing in scope rather than calling an empty cluster healthy", () => {
    const verdict = overviewVerdict({
      ...quiet,
      repositories: { failed: 0, degraded: 0, pending: 0, unknown: 0, suspended: 0, healthy: 0 },
    });
    expect(verdict.health).toBe("unknown");
    expect(verdict.text).toBe("No repositories in scope, nothing stalled, no failing checks.");
  });

  it("is never green while a kind could not be listed, and says which", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [
        { kind: "repositoryReplication", total: 0, byHealth: [], notVisible: 0, refused: true },
        { kind: "snapshotReplication", total: 0, byHealth: [], notVisible: 0, refused: true },
        { kind: "restore", total: 0, byHealth: [], notVisible: 0, refused: true },
      ],
    });
    expect(verdict).toMatchObject({
      health: "unknown",
      text: "Cannot fully check: you may not list replications or restores here.",
    });
  });

  it("names a refused kind beside what failed", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [
        {
          kind: "snapshot",
          total: 1,
          byHealth: [{ health: "failed", count: 1 }],
          notVisible: 0,
          refused: false,
        },
        { kind: "restore", total: 0, byHealth: [], notVisible: 0, refused: true },
      ],
    });
    expect(verdict).toMatchObject({
      health: "failed",
      text: "Needs attention: 1 snapshot failed. You may not list restores here.",
    });
  });

  it("names both a blocked check and a refused kind, each its own sentence", () => {
    const verdict = overviewVerdict({
      ...quiet,
      doctor: { ...quiet.doctor, notPermitted: 1 },
      tallies: [{ kind: "restore", total: 0, byHealth: [], notVisible: 0, refused: true }],
    });
    expect(verdict.text).toBe(
      "Cannot fully check: 1 doctor check could not run with your permissions. You may not list restores here.",
    );
  });
});

describe("overviewVerdict — what the caller may not see", () => {
  const hidden = {
    kind: "snapshotPolicy" as const,
    total: 3,
    byHealth: [{ health: "healthy" as const, count: 1 }],
    notVisible: 2,
    refused: false,
  };

  it("is not unknown and not mostly healthy: it stays out of the verdict", () => {
    const verdict = overviewVerdict({ ...quiet, tallies: [hidden] });
    expect(verdict.health).toBe("healthy");
    expect(verdict.text).not.toMatch(/unknown|Mostly healthy/);
  });

  it("is at most a quiet note", () => {
    const verdict = overviewVerdict({ ...quiet, tallies: [hidden] });
    expect(verdict.note).toBe("2 policies cannot be checked with your permissions.");
    expect(overviewVerdict(quiet).note).toBeUndefined();
  });

  it("does not hide a real unknown beside it", () => {
    const verdict = overviewVerdict({
      ...quiet,
      tallies: [{ ...hidden, byHealth: [{ health: "unknown", count: 1 }] }],
    });
    expect(verdict.text).toBe("Mostly healthy: 1 policy unknown.");
  });
});

describe("overviewVerdict — restores", () => {
  it("says which restores it counts: the last 24h and the unfinished", () => {
    const verdict = overviewVerdict({
      ...quiet,
      windowHours: 24,
      tallies: [
        {
          kind: "restore",
          total: 2,
          byHealth: [{ health: "failed", count: 1 }],
          notVisible: 0,
          refused: false,
        },
      ],
    });
    expect(verdict.text).toBe("Needs attention: 1 restore failed in the last 24h.");
  });
});

describe("overviewVerdict — scannable", () => {
  it("splits the sentence into a short headline and its facts", () => {
    const verdict = overviewVerdict({
      ...quiet,
      stalled: 2,
      doctor: { ...quiet.doctor, fail: 3, warn: 1 },
      unavailable: ["the policies"],
    });
    expect(verdict.headline).toBe("Needs attention");
    expect(verdict.facts).toEqual(["2 objects stalled", "3 doctor checks failing", "1 warning"]);
    expect(verdict.asides).toEqual(["The policies did not load."]);
  });

  it("gives a calm fleet a headline that is the whole answer", () => {
    const verdict = overviewVerdict(quiet);
    expect(verdict.headline).toBe("All 3 repositories healthy");
    expect(verdict.facts).toEqual(["nothing stalled", "no failing checks"]);
  });
});
