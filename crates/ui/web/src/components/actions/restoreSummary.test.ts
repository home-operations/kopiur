import { describe, expect, it } from "vitest";

import { blankAnswers } from "./restoreAnswers";
import { restoreSummary } from "./restoreSummary";

const blank = blankAnswers(undefined);
const filled = {
  ...blank,
  source: { ...blank.source, snapshotName: "nightly-1", snapshotNamespace: "media" },
  target: { ...blank.target, claimName: "data" },
  overwrite: "no",
} as const;

describe("restoreSummary", () => {
  it("names the source and the destination in full, and what happens to existing files", () => {
    expect(restoreSummary(filled, "media")).toEqual({
      source: "media/nightly-1",
      sourceKind: "snapshot",
      destination: "media/data",
      newClaim: false,
      overwrite: "no",
      crossNamespace: undefined,
      paths: 0,
    });
  });

  it("reads a source typed without a namespace as being in the destination's", () => {
    const bare = { ...filled, source: { ...filled.source, snapshotNamespace: "" } };
    expect(restoreSummary(bare, "billing").source).toBe("billing/nightly-1");
    expect(restoreSummary(bare, "billing").crossNamespace).toBeUndefined();
  });

  it("flags a source in another namespace than the destination", () => {
    expect(restoreSummary(filled, "billing").crossNamespace).toEqual({
      source: "media",
      destination: "billing",
    });
  });

  it("leaves unknown what is not answered, and never guesses the overwrite answer", () => {
    const summary = restoreSummary(blank, "");
    expect(summary.source).toBeUndefined();
    expect(summary.destination).toBeUndefined();
    expect(summary.overwrite).toBe("");
  });

  it("names a policy's latest snapshot, a kopia identity, a new claim and a path selection", () => {
    const policy = restoreSummary(
      {
        ...filled,
        sourceKind: "fromPolicy",
        source: { ...blank.source, policyName: "nightly", policyNamespace: "media" },
        targetKind: "pvc",
        target: { ...blank.target, newClaimName: "fresh", size: "1Gi" },
        pathLines: "a\nb",
      },
      "media",
    );
    expect(policy).toMatchObject({
      source: "media/nightly",
      sourceKind: "policy",
      destination: "media/fresh",
      newClaim: true,
      paths: 2,
    });
    const identity = restoreSummary(
      {
        ...filled,
        sourceKind: "identity",
        source: { ...blank.source, username: "kopiur", hostname: "media", identityPath: "/data" },
      },
      "media",
    );
    expect(identity).toMatchObject({ source: "kopiur@media:/data", sourceKind: "identity" });
    expect(identity.crossNamespace).toBeUndefined();
  });
});
