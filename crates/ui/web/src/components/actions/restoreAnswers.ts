/**
 * Everything the restore form holds, as one value: what `RestoreDialog` keeps
 * in state, what its field groups read and patch, and what "back to how it
 * opens" means. Pure, so the count on the closed Advanced section and the
 * blank form are testable without rendering either.
 */

import {
  type OverwriteChoice,
  type SourceInputs,
  type SourceKind,
  type TargetInputs,
  type TargetKind,
  splitPaths,
} from "./restoreBody";

export interface RestoreAnswers {
  /** The namespace the restore is created in, when the page did not fix one. */
  namespace: string;
  /**
   * Whether the reader chose `namespace` themselves. Until they do it is
   * inherited from the source that was picked, and follows the next pick: a
   * destination nobody chose must not stay behind when the source moves to
   * another namespace.
   */
  namespaceChosen: boolean;
  sourceKind: SourceKind;
  source: SourceInputs;
  targetKind: TargetKind;
  target: TargetInputs;
  /** Asked, never defaulted: `""` until someone picks. */
  overwrite: OverwriteChoice;
  // ---- Advanced -----------------------------------------------------------
  /** `spec.selection.paths`, one per line. */
  pathLines: string;
  /** Which of the repository's kopia sources to read; not for a `snapshotRef`. */
  sourcePath: string;
  /** The repository picker's value (`repositoryFromKey`); empty infers it. */
  repository: string;
  projectCredentials: boolean;
  restoreName: string;
}

/** The snapshot a form was opened on. */
export interface SnapshotTarget {
  namespace: string;
  name: string;
}

/**
 * The form as it opens: empty, but for the snapshot it was opened on — and
 * that snapshot's namespace as where to restore, which is where its claim
 * almost always is. `overwrite` is unanswered.
 */
export function blankAnswers(snapshot: SnapshotTarget | undefined): RestoreAnswers {
  return {
    namespace: snapshot?.namespace ?? "",
    namespaceChosen: false,
    sourceKind: "snapshotRef",
    source: {
      snapshotName: snapshot?.name ?? "",
      snapshotNamespace: snapshot?.namespace ?? "",
      policyName: "",
      policyNamespace: "",
      asOf: "",
      offset: "",
      username: "",
      hostname: "",
      identityPath: "",
      snapshotId: "",
    },
    targetKind: "pvcRef",
    target: { claimName: "", newClaimName: "", storageClass: "", size: "" },
    overwrite: "",
    pathLines: "",
    sourcePath: "",
    repository: "",
    projectCredentials: false,
    restoreName: "",
  };
}

/**
 * How many of the Advanced section's answers are set, counting only the ones
 * the chosen source and target would send. Shown on the section while it is
 * closed: a path selection or an explicit repository still shapes the
 * restore, and must not be invisible because its field is folded away.
 */
export function advancedSet(answers: RestoreAnswers): number {
  const filled = (text: string) => text.trim().length > 0;
  const { source, target } = answers;
  const set = [
    splitPaths(answers.pathLines).length > 0,
    filled(answers.repository),
    answers.projectCredentials,
    filled(answers.restoreName),
    answers.sourceKind !== "snapshotRef" && filled(answers.sourcePath),
    answers.sourceKind === "fromPolicy" && filled(source.asOf),
    answers.sourceKind === "fromPolicy" && filled(source.offset),
    answers.sourceKind === "identity" && filled(source.identityPath),
    answers.sourceKind === "identity" && filled(source.snapshotId),
    answers.targetKind === "pvc" && filled(target.storageClass),
  ];
  return set.filter(Boolean).length;
}

/** The namespace of the source that is chosen now; empty when it names none. */
export function sourceNamespace(answers: RestoreAnswers): string {
  switch (answers.sourceKind) {
    case "snapshotRef":
      return answers.source.snapshotNamespace.trim();
    case "fromPolicy":
      return answers.source.policyNamespace.trim();
    case "identity":
      return "";
    default:
      return answers.sourceKind satisfies never;
  }
}

/** Where the files go: namespace, kind of target and claim name — nothing else. */
function destination(answers: RestoreAnswers, fixedNamespace: string | undefined): string {
  const claim =
    answers.targetKind === "pvc" ? answers.target.newClaimName : answers.target.claimName;
  return [(fixedNamespace ?? answers.namespace).trim(), answers.targetKind, claim.trim()].join(
    "\u0000",
  );
}

/**
 * One edit applied to the form, with the two things an edit must take with it.
 *
 * **A destination nobody chose follows the source.** Until the reader picks a
 * namespace themselves it is the active source's: it moves when another
 * snapshot or policy is picked, and is re-derived when the kind of source is
 * switched — back to unanswered for a source that has no namespace.
 *
 * **The overwrite answer is given for one destination.** "Overwrite" said of
 * `media/data` is not an answer about `billing/data`, so whenever the
 * destination changes in any way — the namespace (chosen or inherited), the
 * kind of target, the claim's name — the answer is forgotten and must be
 * given again. It is cleared by the first keystroke that changes a claim's
 * name and then stays unanswered, so typing on is never fought.
 */
export function applyEdit(
  prev: RestoreAnswers,
  change: (prev: RestoreAnswers) => Partial<RestoreAnswers>,
  fixedNamespace?: string,
): RestoreAnswers {
  const next: RestoreAnswers = { ...prev, ...change(prev) };
  if (!next.namespaceChosen) {
    const inherited = sourceNamespace(next);
    if (inherited.length > 0 || next.sourceKind !== prev.sourceKind) next.namespace = inherited;
  }
  if (
    next.overwrite !== "" &&
    destination(next, fixedNamespace) !== destination(prev, fixedNamespace)
  ) {
    next.overwrite = "";
  }
  return next;
}
