import { afterEach, describe, expect, it, vi } from "vitest";

import { readNumber, writeNumber } from "./storage";

const KEY = "kopiur-ui.test-number";

afterEach(() => {
  vi.restoreAllMocks();
  window.localStorage.clear();
});

describe("readNumber / writeNumber", () => {
  it("reads null for an absent, blank or garbage value", () => {
    expect(readNumber(KEY)).toBeNull();
    for (const junk of ["", "  ", "abc", "NaN", "Infinity"]) {
      window.localStorage.setItem(KEY, junk);
      expect(readNumber(KEY), junk).toBeNull();
    }
  });

  it("round-trips a value", () => {
    writeNumber(KEY, 0.35);
    expect(readNumber(KEY)).toBe(0.35);
    writeNumber(KEY, 700);
    expect(readNumber(KEY)).toBe(700);
  });

  it("reads null, and writes without throwing, when storage is blocked", () => {
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("blocked");
    });
    expect(readNumber(KEY)).toBeNull();
    expect(() => {
      writeNumber(KEY, 1);
    }).not.toThrow();
  });
});
