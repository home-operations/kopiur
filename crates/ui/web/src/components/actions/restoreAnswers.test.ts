import { describe, expect, it } from "vitest";

import { advancedSet, blankAnswers } from "./restoreAnswers";

describe("blankAnswers", () => {
  it("opens empty, with overwrite unanswered", () => {
    const blank = blankAnswers(undefined);
    expect(blank.overwrite).toBe("");
    expect(blank.namespace).toBe("");
    expect(blank.source.snapshotName).toBe("");
    expect(blank.projectCredentials).toBe(false);
  });

  it("opens on the snapshot it was given, restoring into that snapshot's namespace", () => {
    const blank = blankAnswers({ namespace: "media", name: "nightly-1" });
    expect(blank.sourceKind).toBe("snapshotRef");
    expect(blank.source.snapshotName).toBe("nightly-1");
    expect(blank.source.snapshotNamespace).toBe("media");
    expect(blank.namespace).toBe("media");
    // The costly question is never pre-answered, whatever the form was opened on.
    expect(blank.overwrite).toBe("");
  });
});

describe("advancedSet", () => {
  const blank = blankAnswers(undefined);

  it("is zero for a form nobody has opened Advanced on", () => {
    expect(advancedSet(blank)).toBe(0);
  });

  it("counts each answer that would be sent", () => {
    expect(
      advancedSet({
        ...blank,
        pathLines: "docs/report.odt\n\n",
        repository: "ClusterRepository/shared",
        projectCredentials: true,
        restoreName: "recover-db",
      }),
    ).toBe(4);
  });

  it("does not count an answer the chosen source or target would not send", () => {
    const stale = {
      ...blank,
      sourcePath: "/pvc/data",
      source: { ...blank.source, offset: "2", snapshotId: "k1" },
      target: { ...blank.target, storageClass: "fast" },
    };
    expect(advancedSet(stale)).toBe(0);
    expect(advancedSet({ ...stale, sourceKind: "fromPolicy" })).toBe(2);
    expect(advancedSet({ ...stale, sourceKind: "identity", targetKind: "pvc" })).toBe(3);
  });
});
