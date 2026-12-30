import { describe, expect, it } from "vitest";

import { filterByName, filteredCount, matchesName, nameQuery } from "./nameFilter";

const rows = [
  { name: "nas", namespace: "media" },
  { name: "offsite", namespace: "media" },
  { name: "dev-repo", namespace: "kopiur-dev" },
  { name: "shared-list", namespace: null },
];

describe("the list name filter", () => {
  it("matches the name or the namespace, ignoring case", () => {
    expect(filterByName(rows, "NAS").map((r) => r.name)).toEqual(["nas"]);
    expect(filterByName(rows, "media").map((r) => r.name)).toEqual(["nas", "offsite"]);
    expect(filterByName(rows, "dev").map((r) => r.name)).toEqual(["dev-repo"]);
  });

  it("matches a qualified name as kubectl prints it", () => {
    expect(filterByName(rows, "media/nas").map((r) => r.name)).toEqual(["nas"]);
    // A cluster-scoped row has no namespace to qualify it with.
    expect(matchesName("/shared", { name: "shared-list", namespace: null })).toBe(false);
  });

  it("keeps every row, in order, when nothing is asked for", () => {
    expect(filterByName(rows, undefined)).toEqual(rows);
    expect(filterByName(rows, "   ")).toEqual(rows);
  });

  it("matches literally: a wildcard character is a character", () => {
    expect(filterByName(rows, "*")).toEqual([]);
    expect(filterByName(rows, "n.s")).toEqual([]);
  });

  it("reads ?q= whatever the router made of it", () => {
    expect(nameQuery("  nas ")).toBe("nas");
    expect(nameQuery(3)).toBe("3");
    expect(nameQuery("")).toBeUndefined();
    expect(nameQuery(null)).toBeUndefined();
    expect(nameQuery(["a"])).toBeUndefined();
  });

  it("says how many are left only when some were filtered out", () => {
    expect(filteredCount(3, 8)).toBe("3 of 8");
    expect(filteredCount(0, 8)).toBe("0 of 8");
    expect(filteredCount(8, 8)).toBeUndefined();
  });
});
