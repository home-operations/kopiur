import { describe, expect, it } from "vitest";

import {
  type SourceInputs,
  blockedReason,
  buildSource,
  parseOffset,
  refValue,
  repositoryFromKey,
  sourceProblem,
  splitRef,
} from "./restoreBody";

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

describe("refValue / splitRef", () => {
  it("joins a picked object with its namespace, and reads it back", () => {
    expect(refValue("nightly-1", "media")).toBe("media/nightly-1");
    expect(splitRef("media/nightly-1")).toEqual({ namespace: "media", name: "nightly-1" });
  });

  it("keeps a typed bare name bare: the restore's own namespace is meant", () => {
    expect(refValue("nightly-1", "")).toBe("nightly-1");
    expect(splitRef(" nightly-1 ")).toEqual({ namespace: "", name: "nightly-1" });
    expect(refValue("", "media")).toBe("");
  });
});

describe("repositoryFromKey", () => {
  it("is unanswered when empty", () => {
    expect(repositoryFromKey("")).toEqual({ state: "none" });
    expect(repositoryFromKey("  ")).toEqual({ state: "none" });
  });

  it.each([
    ["Repository/media/nas", { kind: "Repository", name: "nas", namespace: "media" }],
    ["ClusterRepository/shared", { kind: "ClusterRepository", name: "shared" }],
    ["nas", { kind: "Repository", name: "nas" }],
    ["media/nas", { kind: "Repository", name: "nas", namespace: "media" }],
    ["Repository/nas", { kind: "Repository", name: "nas" }],
  ])("reads %j", (key, ref) => {
    expect(repositoryFromKey(key)).toEqual({ state: "ok", ref });
  });

  it.each(["ClusterRepository/media/shared", "a/b/c", "media/", "/nas", "Repository/a/b/c"])(
    "refuses %j rather than guessing a repository out of it",
    (key) => {
      expect(repositoryFromKey(key).state).toBe("invalid");
    },
  );
});

describe("blockedReason", () => {
  const complete = {
    namespace: "media",
    source: { snapshotRef: { name: "nightly-1" } },
    target: { pvcRef: { name: "data" } },
    overwrite: "no",
    repository: { state: "none" },
  } as const;

  it("is silent once everything is answered", () => {
    expect(blockedReason(complete)).toBeUndefined();
  });

  it("asks for the namespace when the form has none to create in", () => {
    expect(blockedReason({ ...complete, namespace: " " })).toMatch(/Choose the namespace/);
  });

  it("never lets overwrite go unanswered", () => {
    expect(blockedReason({ ...complete, overwrite: "" })).toMatch(/no neutral answer/);
  });

  it("names a repository it cannot read", () => {
    expect(blockedReason({ ...complete, repository: { state: "invalid" } })).toMatch(
      /does not name a repository/,
    );
  });
});
