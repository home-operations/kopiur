import { describe, expect, it } from "vitest";

import { type RestoreAnswers, advancedSet, applyEdit, blankAnswers } from "./restoreAnswers";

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

describe("applyEdit — what an edit takes with it", () => {
  const answered: RestoreAnswers = {
    ...blankAnswers({ namespace: "media", name: "a" }),
    target: { claimName: "data", newClaimName: "", storageClass: "", size: "" },
    overwrite: "yes",
  };
  const edit = (from: RestoreAnswers, change: Partial<RestoreAnswers>, fixed?: string) =>
    applyEdit(from, () => change, fixed);

  it("forgets the overwrite answer when the namespace changes", () => {
    expect(edit(answered, { namespace: "billing", namespaceChosen: true }).overwrite).toBe("");
  });

  it("forgets it when an inherited namespace follows a newly picked source", () => {
    const next = edit(answered, {
      source: { ...answered.source, snapshotName: "b", snapshotNamespace: "billing" },
    });
    expect(next.namespace).toBe("billing");
    expect(next.overwrite).toBe("");
  });

  it("forgets it when the claim is renamed — once, so typing on is not fought", () => {
    const first = edit(answered, { target: { ...answered.target, claimName: "data2" } });
    expect(first.overwrite).toBe("");
    const reanswered: RestoreAnswers = { ...first, overwrite: "no" };
    expect(edit(reanswered, { restoreName: "x" }).overwrite).toBe("no");
  });

  it("forgets it when the kind of target changes, and when a new claim is renamed", () => {
    expect(edit(answered, { targetKind: "pvc" }).overwrite).toBe("");
    const fresh: RestoreAnswers = {
      ...answered,
      targetKind: "pvc",
      target: { ...answered.target, newClaimName: "fresh", size: "1Gi" },
    };
    expect(edit(fresh, { target: { ...fresh.target, newClaimName: "fresher" } }).overwrite).toBe(
      "",
    );
    // A size is not where the files go.
    expect(edit(fresh, { target: { ...fresh.target, size: "2Gi" } }).overwrite).toBe("yes");
  });

  it("keeps it through an edit that leaves the destination where it was", () => {
    expect(edit(answered, { pathLines: "docs/a" }).overwrite).toBe("yes");
    expect(edit(answered, { source: { ...answered.source, snapshotName: "c" } }).overwrite).toBe(
      "yes",
    );
    // On a page that fixed the namespace the form's own one is not the destination.
    expect(
      edit(
        answered,
        { source: { ...answered.source, snapshotName: "b", snapshotNamespace: "billing" } },
        "media",
      ).overwrite,
    ).toBe("yes");
  });

  it("re-derives a destination nobody chose from the source that is now active", () => {
    const bare: RestoreAnswers = {
      ...blankAnswers(undefined),
      namespace: "media",
      source: {
        ...blankAnswers(undefined).source,
        snapshotName: "a",
        snapshotNamespace: "media",
        policyName: "ledger",
        policyNamespace: "billing",
      },
    };
    expect(edit(bare, { sourceKind: "fromPolicy" }).namespace).toBe("billing");
    // A kopia identity has no namespace: the destination goes back to unanswered.
    expect(edit(bare, { sourceKind: "identity" }).namespace).toBe("");
    // A chosen destination is the reader's, whatever the source does.
    expect(edit({ ...bare, namespaceChosen: true }, { sourceKind: "fromPolicy" }).namespace).toBe(
      "media",
    );
  });
});
