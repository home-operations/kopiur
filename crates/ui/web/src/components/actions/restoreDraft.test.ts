import { describe, expect, it } from "vitest";

import type { RestoreBody } from "../../api/types";
import { type RestoreAnswers, blankAnswers } from "./restoreAnswers";
import { draftBody, restoreDraft, restoreSentences, sentencesText } from "./restoreDraft";

const blank = blankAnswers(undefined);
const NS = "media";

/** Every source the form can express, each option off and on. */
const SOURCES: Partial<RestoreAnswers>[] = [];
for (const ns of ["", "billing"]) {
  SOURCES.push({
    sourceKind: "snapshotRef",
    source: { ...blank.source, snapshotName: "nightly-1", snapshotNamespace: ns },
  });
  for (const asOf of ["", "2026-09-08T02:00:00Z"]) {
    for (const offset of ["", "0", "1", "3"]) {
      SOURCES.push({
        sourceKind: "fromPolicy",
        source: { ...blank.source, policyName: "nightly", policyNamespace: ns, asOf, offset },
      });
    }
  }
}
for (const identityPath of ["", "/data"]) {
  for (const snapshotId of ["", "k9f2aa"]) {
    SOURCES.push({
      sourceKind: "identity",
      source: { ...blank.source, username: "kopiur", hostname: "host-1", identityPath, snapshotId },
    });
  }
}
const TARGETS: Partial<RestoreAnswers>[] = [
  { targetKind: "pvcRef", target: { ...blank.target, claimName: "data" } },
  { targetKind: "pvc", target: { ...blank.target, newClaimName: "fresh", size: "5Gi" } },
  {
    targetKind: "pvc",
    target: { ...blank.target, newClaimName: "fresh", size: "5Gi", storageClass: "fast" },
  },
];
const OPTIONS: Partial<RestoreAnswers>[] = [
  {},
  { sourcePath: "/pvc/data" },
  { repository: "ClusterRepository/shared" },
  { repository: "Repository/vault/nas" },
  { repository: "nas" },
  { pathLines: "docs/a\nmusic/b" },
  { projectCredentials: true },
  { restoreName: "recover-db" },
  {
    sourcePath: "/pvc/data",
    repository: "Repository/vault/nas",
    pathLines: "docs/a",
    projectCredentials: true,
  },
];

/** Every value the body carries that changes what is read or written, as the sentence must show it. */
function mustSay(body: RestoreBody): string[] {
  const say: string[] = [];
  const { source, target } = body;
  if ("snapshotRef" in source) {
    say.push(
      `snapshot ${source.snapshotRef.namespace ?? body.namespace}/${source.snapshotRef.name}`,
    );
  } else if ("fromPolicy" in source) {
    const p = source.fromPolicy;
    say.push(`of policy ${p.namespace ?? body.namespace}/${p.name}`);
    if (p.asOf != null) say.push(`as of ${p.asOf}`);
    say.push((p.offset ?? 0) > 0 ? `${String(p.offset)} step` : "the latest snapshot of");
  } else {
    const i = source.identity;
    say.push(`${i.username}@${i.hostname}${i.sourcePath != null ? `:${i.sourcePath}` : ""}`);
    say.push(i.snapshotId != null ? `kopia snapshot ${i.snapshotId} of` : "the newest snapshot of");
  }
  if ("pvc" in target) {
    say.push(`into ${body.namespace}/${target.pvc.name}, a claim of ${target.pvc.size}`);
    if (target.pvc.storageClassName != null)
      say.push(`storage class ${target.pvc.storageClassName}`);
  } else {
    say.push(`into ${body.namespace}/${target.pvcRef.name}.`);
  }
  if (body.sourcePath != null) say.push(`Reads the source path ${body.sourcePath}.`);
  if (body.repository != null) {
    const r = body.repository;
    say.push(
      r.kind === "ClusterRepository"
        ? `Reads from repository ClusterRepository/${r.name}.`
        : `Reads from repository Repository/${r.namespace ?? body.namespace}/${r.name}.`,
    );
  }
  if (body.paths != null) say.push(`Only ${String(body.paths.length)} selected path`);
  if (body.credentialProjection === true) say.push(`Secret is copied into ${body.namespace}.`);
  say.push(
    body.overwrite === true ? "Existing files are overwritten." : "Existing files are left alone.",
  );
  return say;
}

/** What the sentence must NOT say, given what the body does not carry. */
function mustNotSay(body: RestoreBody): string[] {
  const not: string[] = [];
  const { source } = body;
  if ("fromPolicy" in source) {
    if (source.fromPolicy.asOf == null) not.push("as of");
    if ((source.fromPolicy.offset ?? 0) > 0) not.push("the latest snapshot of");
    else not.push("before the latest");
  }
  if ("identity" in source) {
    not.push(source.identity.snapshotId != null ? "the newest snapshot" : "kopia snapshot");
  }
  if (body.sourcePath == null) not.push("Reads the source path");
  if (body.repository == null) not.push("Reads from repository");
  if (body.paths == null) not.push("selected path");
  if (body.credentialProjection !== true) not.push("Secret is copied");
  not.push(body.overwrite === true ? "left alone" : "are overwritten.");
  not.push("not answered", "not chosen", "not named");
  return not;
}

describe("the restore's sentence and its request body are one thing", () => {
  const cases: RestoreAnswers[] = [];
  for (const source of SOURCES) {
    for (const target of TARGETS) {
      for (const option of OPTIONS) {
        for (const overwrite of ["yes", "no"] as const) {
          cases.push({ ...blank, ...source, ...target, ...option, overwrite });
        }
      }
    }
  }

  it("covers every source kind, target kind and option", () => {
    expect(cases.length).toBe(SOURCES.length * TARGETS.length * OPTIONS.length * 2);
    expect(new Set(cases.map((c) => c.sourceKind)).size).toBe(3);
  });

  it("says everything the submitted body carries, and nothing it does not", () => {
    for (const answers of cases) {
      const draft = restoreDraft(answers, NS);
      const body = draftBody(draft);
      if (body === undefined) throw new Error(`no body for ${JSON.stringify(answers)}`);
      const text = sentencesText(restoreSentences(draft));
      for (const fragment of mustSay(body)) {
        expect(text, JSON.stringify(body)).toContain(fragment);
      }
      for (const fragment of mustNotSay(body)) {
        expect(text, JSON.stringify(body)).not.toContain(fragment);
      }
      const crosses =
        ("snapshotRef" in body.source && (body.source.snapshotRef.namespace ?? NS) !== NS) ||
        ("fromPolicy" in body.source && (body.source.fromPolicy.namespace ?? NS) !== NS);
      expect(text.includes("a different namespace"), JSON.stringify(body)).toBe(crosses);
    }
  });

  it("never carries a source path for a snapshotRef, in the body or the sentence", () => {
    const draft = restoreDraft(
      {
        ...blank,
        source: { ...blank.source, snapshotName: "nightly-1" },
        target: { ...blank.target, claimName: "data" },
        sourcePath: "/stale",
        overwrite: "no",
      },
      NS,
    );
    expect(draftBody(draft)).not.toHaveProperty("sourcePath");
    expect(sentencesText(restoreSentences(draft))).not.toContain("/stale");
  });

  it("says what is not answered yet, and builds no body until it is", () => {
    const draft = restoreDraft(blank, "");
    expect(draftBody(draft)).toBeUndefined();
    const text = sentencesText(restoreSentences(draft));
    expect(text).toContain("a source not chosen yet");
    expect(text).toContain("a claim not named yet, in a namespace not chosen yet");
    expect(text).toContain("Whether existing files are overwritten is not answered yet.");
  });

  it("builds no body around a repository it cannot read", () => {
    const draft = restoreDraft(
      {
        ...blank,
        source: { ...blank.source, snapshotName: "nightly-1" },
        target: { ...blank.target, claimName: "data" },
        repository: "a/b/c",
        overwrite: "no",
      },
      NS,
    );
    expect(draftBody(draft)).toBeUndefined();
  });
});
