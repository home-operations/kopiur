import { describe, expect, it } from "vitest";

import { type SourceInputs, buildSource, parseOffset, sourceProblem } from "./restoreBody";

const inputs = (offset: string): SourceInputs => ({
  snapshotName: "",
  snapshotNamespace: "",
  policyName: "nightly",
  policyNamespace: "",
  asOf: "",
  offset,
  username: "",
  hostname: "",
  identityPath: "",
  snapshotId: "",
});

describe("parseOffset", () => {
  it("is absent when the box is empty or blank", () => {
    expect(parseOffset("")).toEqual({ state: "none" });
    expect(parseOffset("   ")).toEqual({ state: "none" });
  });

  it.each([
    ["0", 0],
    ["2", 2],
    [" 12 ", 12],
    ["007", 7],
  ])("reads %j as %i steps", (text, steps) => {
    expect(parseOffset(text)).toEqual({ state: "ok", steps });
  });

  it.each(["-1", "one", "2abc", "1.5", "1e3", "+2", "0x10", "2 3", "99999999999999999999"])(
    "refuses %j rather than guessing a number out of it",
    (text) => {
      expect(parseOffset(text).state).toBe("invalid");
    },
  );
});

describe("buildSource — fromPolicy", () => {
  it("carries a whole number of steps back", () => {
    expect(buildSource("fromPolicy", inputs("2"))).toEqual({
      fromPolicy: { name: "nightly", offset: 2 },
    });
  });

  it("leaves offset out only when nothing was typed", () => {
    expect(buildSource("fromPolicy", inputs(""))).toEqual({ fromPolicy: { name: "nightly" } });
  });

  it.each(["-1", "one", "2abc"])(
    "builds nothing for %j: dropping it would restore the LATEST snapshot instead",
    (text) => {
      expect(buildSource("fromPolicy", inputs(text))).toBeUndefined();
      expect(sourceProblem("fromPolicy", inputs(text))).toMatch(
        /Steps back must be a whole number/,
      );
    },
  );

  it("has no problem with a usable answer, or with a source that has no steps back", () => {
    expect(sourceProblem("fromPolicy", inputs("3"))).toBeUndefined();
    expect(sourceProblem("fromPolicy", inputs(""))).toBeUndefined();
    expect(sourceProblem("snapshotRef", inputs("junk"))).toBeUndefined();
  });
});
