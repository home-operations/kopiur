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

/** What the "Steps back" box holds: nothing, a usable count, or something else. */
export type Offset = { state: "none" } | { state: "ok"; steps: number } | { state: "invalid" };

/** Why an unusable "Steps back" holds the confirm button. */
export const OFFSET_PROBLEM =
  "Steps back must be a whole number, 0 or more: 0 is the latest snapshot, 1 the one before it.";

/**
 * Read the "Steps back" box. Only digits are a number: `parseInt` would read
 * `2abc` as 2 and turn `-1` or `one` into nothing at all — and nothing is
 * "the latest snapshot", which is not what anyone typing `one` asked to
 * restore. Anything else is `invalid`, and the dialog refuses to send it.
 */
export function parseOffset(text: string): Offset {
  const typed = text.trim();
  if (typed.length === 0) {
    return { state: "none" };
  }
  if (!/^\d+$/.test(typed)) {
    return { state: "invalid" };
  }
  const steps = Number(typed);
  return Number.isSafeInteger(steps) ? { state: "ok", steps } : { state: "invalid" };
}

/**
 * What is wrong with a field of the chosen source that *was* filled in, or
 * `undefined`. Distinct from an incomplete source: this is an answer the
 * dialog must not send, said in its own words.
 */
export function sourceProblem(kind: SourceKind, input: SourceInputs): string | undefined {
  return kind === "fromPolicy" && parseOffset(input.offset).state === "invalid"
    ? OFFSET_PROBLEM
    : undefined;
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
 * of that variant is still empty — or holds something that cannot be sent
 * (`sourceProblem`).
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
      const offset = parseOffset(input.offset);
      if (offset.state === "invalid") {
        return undefined;
      }
      return {
        fromPolicy: {
          name,
          ...(ns.length > 0 ? { namespace: ns } : {}),
          ...(asOf.length > 0 ? { asOf } : {}),
          ...(offset.state === "ok" ? { offset: offset.steps } : {}),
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
 * A picked object as one string: `namespace/name`, or the bare name when it
 * was typed without one (the restore's own namespace is then meant). A
 * Kubernetes name holds no `/`, so the split is unambiguous.
 */
export function refValue(name: string, namespace: string): string {
  const n = name.trim();
  const ns = namespace.trim();
  return n.length === 0 ? "" : ns.length > 0 ? `${ns}/${n}` : n;
}

/** {@link refValue} read back; text after a second `/` stays in the name, never dropped. */
export function splitRef(value: string): { namespace: string; name: string } {
  const text = value.trim();
  const at = text.indexOf("/");
  return at === -1
    ? { namespace: "", name: text }
    : { namespace: text.slice(0, at), name: text.slice(at + 1) };
}

/** The repository question: unanswered, a reference, or text that names none. */
export type RepositoryChoice =
  | { state: "none" }
  | { state: "ok"; ref: RepositoryRefBody }
  | { state: "invalid" };

/** Why an unreadable repository holds the confirm button. */
export const REPOSITORY_PROBLEM =
  "That does not name a repository. Pick one, or type Repository/<namespace>/<name>, ClusterRepository/<name>, or a bare name for a Repository in the restore's namespace.";

/**
 * The repository picker's value as the wire reference. A picked option is a
 * qualified key (`Repository/<ns>/<name>`, `ClusterRepository/<name>`); typed
 * text may also be a bare name or `<ns>/<name>`, both a `Repository`. A
 * `ClusterRepository` never carries a namespace — the CRD forbids one.
 */
export function repositoryFromKey(key: string): RepositoryChoice {
  const parts = key.trim().split("/");
  const [first = "", second = "", third = ""] = parts;
  if (first.length === 0 && parts.length === 1) return { state: "none" };
  if (parts.some((part) => part.length === 0) || parts.length > 3) return { state: "invalid" };
  if (first === "ClusterRepository") {
    return parts.length === 2
      ? { state: "ok", ref: { kind: first, name: second } }
      : { state: "invalid" };
  }
  if (first === "Repository" && parts.length > 1) {
    return parts.length === 3
      ? { state: "ok", ref: { kind: first, name: third, namespace: second } }
      : { state: "ok", ref: { kind: first, name: second } };
  }
  if (parts.length === 1) return { state: "ok", ref: { kind: "Repository", name: first } };
  if (parts.length === 2) {
    return { state: "ok", ref: { kind: "Repository", name: second, namespace: first } };
  }
  return { state: "invalid" };
}

/** What still holds the confirm button, as the dialog knows it. */
export interface RestoreAnswered {
  /** The namespace the restore is created in; empty while unanswered. */
  namespace: string;
  source: RestoreSourceBody | undefined;
  target: RestoreTargetBody | undefined;
  overwrite: OverwriteChoice;
  repository: RepositoryChoice;
}

/** Which unanswered question is holding the confirm button, in one sentence. */
export function blockedReason({
  namespace,
  source,
  target,
  overwrite,
  repository,
}: RestoreAnswered): string | undefined {
  if (source === undefined) {
    return "The source is not complete; fill in every field it needs.";
  }
  if (namespace.trim().length === 0) {
    return "Choose the namespace to restore into: the claim it writes must be in it.";
  }
  if (target === undefined) {
    return "The target is not complete; name the claim, and give a new claim a size.";
  }
  if (overwrite === "") {
    return "Say what happens to files already at the target. There is no neutral answer: unset means kopia overwrites them.";
  }
  if (repository.state === "invalid") {
    return REPOSITORY_PROBLEM;
  }
  return undefined;
}
