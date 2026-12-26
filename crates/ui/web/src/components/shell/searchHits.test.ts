import { describe, expect, it } from "vitest";

import { type Hit, rankHits } from "./searchHits";

const hit = (kind: Hit["kind"], name: string): Hit => ({ kind, name, namespace: "media" });

describe("rankHits", () => {
  it("puts the exact name first, then names that start with it, across every kind", () => {
    const hits = [
      hit("repository", "my-app-data"),
      hit("snapshotPolicy", "app-data"),
      hit("snapshot", "app-data-manual"),
      hit("restore", "app"),
      hit("maintenance", "happy"),
    ];
    expect(rankHits(hits, "app", 8).shown.map((h) => h.name)).toEqual([
      "app",
      "app-data",
      "app-data-manual",
      "my-app-data",
      "happy",
    ]);
  });

  it("is not case sensitive, and keeps the given order within a rank", () => {
    const hits = [
      hit("repository", "Nas-b"),
      hit("snapshotPolicy", "nas-a"),
      hit("restore", "NAS"),
    ];
    expect(rankHits(hits, "nas", 8).shown.map((h) => h.name)).toEqual(["NAS", "Nas-b", "nas-a"]);
  });

  it("cuts at the limit after ranking, and says how many more there are", () => {
    const hits = [
      ...Array.from({ length: 10 }, (_, i) => hit("snapshot", `x-nightly-${String(i)}`)),
      hit("snapshotPolicy", "nightly"),
    ];
    const { shown, more } = rankHits(hits, "nightly", 8);
    expect(shown).toHaveLength(8);
    // The exact match was last in, and is first out.
    expect(shown[0]).toMatchObject({ kind: "snapshotPolicy", name: "nightly" });
    expect(more).toBe(3);
  });

  it("counts matches the server held back in how many more", () => {
    expect(rankHits([hit("snapshot", "a-1")], "a", 8, 40).more).toBe(40);
  });
});
