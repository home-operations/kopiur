import { describe, expect, it } from "vitest";

import type { OverviewView } from "../api/types";
import { navTally } from "./navTally";

const overview: OverviewView = {
  snapshotWindowHours: 24,
  generatedAt: "2026-10-08T12:00:00Z",
  kinds: [
    {
      kind: "repository",
      total: 2,
      byHealth: [
        { health: "failed", count: 1 },
        { health: "healthy", count: 1 },
      ],
      notVisible: 0,
      refused: false,
    },
    {
      kind: "clusterRepository",
      total: 1,
      byHealth: [{ health: "healthy", count: 1 }],
      notVisible: 0,
      refused: false,
    },
    {
      kind: "maintenance",
      total: 1,
      byHealth: [{ health: "healthy", count: 1 }],
      notVisible: 0,
      refused: false,
    },
    {
      kind: "snapshotPolicy",
      total: 2,
      byHealth: [{ health: "healthy", count: 2 }],
      notVisible: 0,
      refused: false,
    },
    { kind: "snapshotSchedule", total: 0, byHealth: [], notVisible: 0, refused: false },
    {
      kind: "snapshot",
      total: 4,
      byHealth: [
        { health: "healthy", count: 2 },
        { health: "failed", count: 1 },
        { health: "unknown", count: 1 },
      ],
      notVisible: 0,
      refused: false,
    },
    { kind: "restore", total: 0, byHealth: [], notVisible: 0, refused: false },
    {
      kind: "repositoryReplication",
      total: 1,
      byHealth: [{ health: "pending", count: 1 }],
      notVisible: 0,
      refused: false,
    },
    {
      kind: "snapshotReplication",
      total: 1,
      byHealth: [{ health: "healthy", count: 1 }],
      notVisible: 0,
      refused: false,
    },
  ],
};

describe("navTally", () => {
  it("merges the two repository kinds and the two replication kinds", () => {
    expect(navTally(overview, "/repositories")?.total).toBe(3);
    expect(navTally(overview, "/replications")?.total).toBe(2);
    expect(navTally(overview, "/maintenance")?.total).toBe(1);
  });

  it("orders the parts worst first and says them in words", () => {
    const snapshots = navTally(overview, "/snapshots");
    expect(snapshots?.parts).toEqual([
      { key: "failed", n: 1 },
      { key: "unknown", n: 1 },
      { key: "healthy", n: 2 },
    ]);
    expect(snapshots?.failing).toBe(1);
    expect(snapshots?.words).toBe("4 in the last 24h: 1 failed, 1 unknown, 2 ok");
    expect(navTally(overview, "/policies")?.words).toBe("2: 2 ok");
  });

  it("says an empty kind is empty", () => {
    const schedules = navTally(overview, "/schedules");
    expect(schedules?.total).toBe(0);
    expect(schedules?.parts).toEqual([]);
    expect(schedules?.words).toBe("none in scope");
  });

  it("has nothing for the sections that list no kind", () => {
    for (const to of ["/", "/topology", "/doctor"] as const) {
      expect(navTally(overview, to)).toBeNull();
    }
  });

  it("has nothing when the overview has not been read", () => {
    expect(navTally(undefined, "/repositories")).toBeNull();
  });

  it("draws no count for a section whose kinds the caller may not list", () => {
    const refused: OverviewView = {
      ...overview,
      kinds: overview.kinds.map((k) =>
        k.kind === "restore" ? { ...k, total: 0, byHealth: [], notVisible: 0, refused: true } : k,
      ),
    };
    const tally = navTally(refused, "/restores");
    expect(tally?.refused).toBe(true);
    expect(tally?.words).toBe("not permitted to list here");
  });

  it("counts what it may read when only one of a section's kinds is refused", () => {
    const refused: OverviewView = {
      ...overview,
      kinds: overview.kinds.map((k) =>
        k.kind === "repositoryReplication"
          ? { ...k, total: 0, byHealth: [], notVisible: 0, refused: true }
          : k,
      ),
    };
    const tally = navTally(refused, "/replications");
    expect(tally?.refused).toBe(false);
    expect(tally?.total).toBe(1);
    expect(tally?.words).toBe("1: 1 ok; some not permitted to list here");
  });
});

describe("navTally — restores", () => {
  const withRestores = (total: number, failed: number, notVisible = 0): OverviewView => ({
    ...overview,
    kinds: overview.kinds.map((k) =>
      k.kind === "restore"
        ? {
            ...k,
            total,
            byHealth: [
              ...(failed > 0 ? [{ health: "failed" as const, count: failed }] : []),
              ...(total - failed > 0
                ? [{ health: "healthy" as const, count: total - failed }]
                : []),
            ],
            notVisible,
          }
        : k,
    ),
  });

  it("says the count is the last 24h plus the unfinished", () => {
    const tally = navTally(withRestores(3, 1), "/restores");
    expect(tally?.words).toBe("3 in the last 24h or unfinished: 1 failed, 2 ok");
    expect(tally?.window).toBe("recent");
  });

  it("says so in the zero case too: none is not no restores at all", () => {
    const tally = navTally(withRestores(0, 0), "/restores");
    expect(tally?.words).toBe("none in the last 24h or unfinished");
    expect(tally?.window).toBe("recent");
  });
});

describe("navTally — what the caller may not see", () => {
  it("counts it apart from unknown, and says so quietly", () => {
    const hidden: OverviewView = {
      ...overview,
      kinds: overview.kinds.map((k) =>
        k.kind === "snapshotPolicy" ? { ...k, total: 3, notVisible: 1 } : k,
      ),
    };
    const tally = navTally(hidden, "/policies");
    expect(tally?.parts).toEqual([{ key: "healthy", n: 2 }]);
    expect(tally?.failing).toBe(0);
    expect(tally?.words).toBe("3: 2 ok; 1 cannot be checked with your permissions");
  });
});
