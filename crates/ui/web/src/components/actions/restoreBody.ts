/**
 * The restore form's pure half: its answers turned into the wire `RestoreBody`
 * pieces, and the sentence naming whichever answer still holds the confirm
 * button. No React here, so every rule is testable on its own and the dialog
 * (`RestoreDialog.tsx`) is only state and markup.
 */

import type { RepositoryRefBody, RestoreSourceBody, RestoreTargetBody } from "../../api/types";
import { assertNever } from "../../util/assertNever";

export type SourceKind = "snapshotRef" | "fromPolicy" | "identity";
export type TargetKind = "pvcRef" | "pvc";
/** The overwrite question's three states: unanswered, and the two answers. */
export type OverwriteChoice = "" | "yes" | "no";

/** The non-blank lines of the paths box, unchanged — `spec.selection.paths`. */
export function splitPaths(lines: string): string[] {
  // Each non-blank line VERBATIM: a leading or trailing space is part of a
  // filename (`docs/report ` is not `docs/report`), so trimming would select a
  // different file. Only a pasted CRLF's `\r` is dropped, and whitespace-only
  // lines are skipped.
  return lines
    .split("\n")
    .map((line) => line.replace(/\r$/, ""))
    .filter((line) => line.trim().length > 0);
}

/** Every free-text field the source and target variants need. */
export interface SourceInputs {
  snapshotName: string;
  snapshotNamespace: string;
  policyName: string;
  policyNamespace: string;
  asOf: string;
  offset: string;
  username: string;
  hostname: string;
  identityPath: string;
  snapshotId: string;
}

/**
 * The chosen source as the wire union, or `undefined` while a required field
 * of that variant is still empty.
 *
 * Exhaustive over `SourceKind`: a fourth source variant cannot be added to
 * the wire type and quietly go unbuilt here.
 */
export function buildSource(kind: SourceKind, input: SourceInputs): RestoreSourceBody | undefined {
  switch (kind) {
    case "snapshotRef": {
      const name = input.snapshotName.trim();
      const ns = input.snapshotNamespace.trim();
      return name.length === 0
        ? undefined
        : { snapshotRef: { name, ...(ns.length > 0 ? { namespace: ns } : {}) } };
    }
    case "fromPolicy": {
      const name = input.policyName.trim();
      if (name.length === 0) {
        return undefined;
      }
      const ns = input.policyNamespace.trim();
      const asOf = input.asOf.trim();
      const steps = Number.parseInt(input.offset.trim(), 10);
      return {
        fromPolicy: {
          name,
          ...(ns.length > 0 ? { namespace: ns } : {}),
          ...(asOf.length > 0 ? { asOf } : {}),
          ...(Number.isFinite(steps) && steps >= 0 ? { offset: steps } : {}),
        },
      };
    }
    case "identity": {
      const username = input.username.trim();
      const hostname = input.hostname.trim();
      if (username.length === 0 || hostname.length === 0) {
        return undefined;
      }
      const path = input.identityPath.trim();
      const id = input.snapshotId.trim();
      return {
        identity: {
          username,
          hostname,
          ...(path.length > 0 ? { sourcePath: path } : {}),
          ...(id.length > 0 ? { snapshotId: id } : {}),
        },
      };
    }
    default:
      return assertNever(kind, "SourceKind");
  }
}

export interface TargetInputs {
  claimName: string;
  newClaimName: string;
  storageClass: string;
  size: string;
}

/** The chosen target as the wire union, or `undefined` while incomplete. */
export function buildTarget(kind: TargetKind, input: TargetInputs): RestoreTargetBody | undefined {
  switch (kind) {
    case "pvcRef": {
      const name = input.claimName.trim();
      return name.length === 0 ? undefined : { pvcRef: { name } };
    }
    case "pvc": {
      const name = input.newClaimName.trim();
      const size = input.size.trim();
      if (name.length === 0 || size.length === 0) {
        return undefined;
      }
      const storageClassName = input.storageClass.trim();
      return {
        pvc: {
          name,
          size,
          ...(storageClassName.length > 0 ? { storageClassName } : {}),
        },
      };
    }
    default:
      return assertNever(kind, "TargetKind");
  }
}

/**
 * An explicit repository reference, or `undefined` to let the server infer
 * one from the source. A `ClusterRepository` never carries a namespace — the
 * CRD forbids one and the handler drops it.
 */
export function buildRepository(
  kind: string,
  name: string,
  namespace: string,
): RepositoryRefBody | undefined {
  const trimmed = name.trim();
  if (kind.length === 0 || trimmed.length === 0) {
    return undefined;
  }
  const ns = namespace.trim();
  return {
    kind,
    name: trimmed,
    ...(kind === "Repository" && ns.length > 0 ? { namespace: ns } : {}),
  };
}

/** Which unanswered question is holding the confirm button, in one sentence. */
export function blockedReason(
  source: RestoreSourceBody | undefined,
  target: RestoreTargetBody | undefined,
  overwrite: OverwriteChoice,
  repositoryKind: string,
  repositoryName: string,
): string | undefined {
  if (source === undefined) {
    return "The source is not complete; fill in every field it needs.";
  }
  if (target === undefined) {
    return "The target is not complete; name the claim, and give a new claim a size.";
  }
  if (overwrite === "") {
    return "Say what happens to files already at the target. There is no neutral answer: unset means kopia overwrites them.";
  }
  if (repositoryKind.length > 0 && repositoryName.trim().length === 0) {
    return "A repository kind was chosen but not named. Name it, or pick “Infer it from the source”.";
  }
  return undefined;
}
