import { describe, expect, it } from "vitest";

import { pageWindow } from "./pagination";

describe("pageWindow", () => {
  it("reads an empty page as 0–0 with no next page", () => {
    const window = pageWindow({ offset: 0, limit: 20, shown: 0, total: 0 });
    expect(window.first).toBe(0);
    expect(window.last).toBe(0);
    expect(window.nextOffset).toBeNull();
    expect(window.previousOffset).toBeNull();
  });

  it("reads a past-end offset as 0–0, stepping back by limit from the end", () => {
    const limit = 20;
    expect(pageWindow({ offset: 60, limit, shown: 0, total: 50 })).toEqual({
      first: 0,
      last: 0,
      total: 50,
      previousOffset: 50 - limit,
      nextOffset: null,
    });
  });

  it("describes a full first page and steps forward by it", () => {
    expect(pageWindow({ offset: 0, limit: 20, shown: 20, total: 50 })).toEqual({
      first: 1,
      last: 20,
      total: 50,
      previousOffset: null,
      nextOffset: 20,
    });
  });

  it("steps by what arrived on a server-clamped page, not by the limit asked for", () => {
    // The browse tree clamps `limit` to MAX_TREE_LIMIT, so stepping by the
    // request could skip entries that were never shown.
    const window = pageWindow({ offset: 4, limit: 9000, shown: 3, total: 10 });
    expect(window.nextOffset).toBe(7);
    expect(window.first).toBe(5);
    expect(window.last).toBe(7);
  });

  it("describes the first page of a directory with more to come", () => {
    expect(pageWindow({ offset: 0, limit: 500, shown: 2, total: 1200 })).toEqual({
      first: 1,
      last: 2,
      total: 1200,
      previousOffset: null,
      nextOffset: 2,
    });
  });

  it("offers no next page once the window reaches the total", () => {
    expect(pageWindow({ offset: 0, limit: 500, shown: 2, total: 2 }).nextOffset).toBeNull();
  });

  it("never lands Previous on another empty page from far past the end", () => {
    // A directory of 3 entries at offset 900: stepping back by the limit alone
    // (400) would be another empty page.
    expect(pageWindow({ offset: 900, limit: 500, shown: 0, total: 3 })).toEqual({
      first: 0,
      last: 0,
      total: 3,
      previousOffset: 0,
      nextOffset: null,
    });
  });

  it("clamps the previous offset to the start", () => {
    expect(pageWindow({ offset: 10, limit: 500, shown: 1, total: 11 }).previousOffset).toBe(0);
  });

  it("steps back by what was shown when the server carries no limit", () => {
    expect(pageWindow({ offset: 30, limit: 0, shown: 10, total: 100 }).previousOffset).toBe(20);
  });

  it("never links Previous back to the same empty page when the server carries no limit", () => {
    // Past the end with limit <= 0 and nothing shown: a step of `shown` (0)
    // would make Previous point at `total`, another empty page.
    for (const limit of [0, -1]) {
      const window = pageWindow({ offset: 60, limit, shown: 0, total: 50 });
      expect(window.previousOffset).toBe(49);
      expect(window.first).toBe(0);
      expect(window.nextOffset).toBeNull();
    }
    expect(pageWindow({ offset: 5, limit: 0, shown: 0, total: 0 }).previousOffset).toBe(0);
  });

  it("ignores a negative offset", () => {
    expect(pageWindow({ offset: -5, limit: 20, shown: 20, total: 50 }).first).toBe(1);
  });
});
