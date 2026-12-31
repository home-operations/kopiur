/**
 * The restore a form's answers add up to, built once: the request body that
 * is sent (`draftBody`) and the sentence that says what it does
 * (`restoreSentences`) both read this one value, so the sentence cannot
 * describe a different restore from the one submitted.
 *
 * A draft holds every part that is already known — a source chosen before a
 * claim is named still shows in the sentence — and the body exists only once
 * nothing required is missing.
 */

import type { RestoreBody, RestoreSourceBody, RestoreTargetBody } from "../../api/types";
import type { RestoreAnswers } from "./restoreAnswers";
import {
  type OverwriteChoice,
  type RepositoryChoice,
  buildSource,
  buildTarget,
  repositoryFromKey,
  splitPaths,
} from "./restoreBody";

export interface RestoreDraft {
  /** The namespace the restore is created in, and its claim's; empty while unchosen. */
  namespace: string;
  source: RestoreSourceBody | undefined;
  target: RestoreTargetBody | undefined;
  overwrite: OverwriteChoice;
  repository: RepositoryChoice;
  /** Which kopia source path to read; empty for none. Never set for a `snapshotRef`. */
  sourcePath: string;
  paths: string[];
  name: string;
  credentialProjection: boolean;
}

/** `namespace` is the one the page fixed, or the form's own answer. */
export function restoreDraft(answers: RestoreAnswers, namespace: string): RestoreDraft {
  return {
    namespace: namespace.trim(),
    source: buildSource(answers.sourceKind, answers.source),
    target: buildTarget(answers.targetKind, answers.target),
    overwrite: answers.overwrite,
    repository: repositoryFromKey(answers.repository),
    // `sourcePath` is meaningless for a snapshotRef and the handler refuses
    // it, so it is never carried into the body from a stale input.
    sourcePath: answers.sourceKind === "snapshotRef" ? "" : answers.sourcePath.trim(),
    paths: splitPaths(answers.pathLines),
    name: answers.restoreName.trim(),
    credentialProjection: answers.projectCredentials,
  };
}

/** The request body, or `undefined` while a required answer is missing. */
export function draftBody(draft: RestoreDraft): RestoreBody | undefined {
  const { source, target, overwrite, namespace, repository } = draft;
  if (
    source === undefined ||
    target === undefined ||
    overwrite === "" ||
    namespace.length === 0 ||
    repository.state === "invalid"
  ) {
    return undefined;
  }
  return {
    namespace,
    source,
    target,
    overwrite: overwrite === "yes",
    ...(draft.name.length > 0 ? { name: draft.name } : {}),
    ...(draft.sourcePath.length > 0 ? { sourcePath: draft.sourcePath } : {}),
    ...(draft.paths.length > 0 ? { paths: draft.paths } : {}),
    ...(repository.state === "ok" ? { repository: repository.ref } : {}),
    ...(draft.credentialProjection ? { credentialProjection: true } : {}),
  };
}

/** A piece of a sentence: words, or an identifier set in monospace. */
export type Part = string | { code: string };

/** One sentence of the summary; `strong` for the ones that must not be skimmed. */
export interface Sentence {
  parts: Part[];
  strong?: boolean;
}

const code = (text: string): Part => ({ code: text });

/** `namespace/name`, the namespace defaulting to the restore's own, as the server reads it. */
function qualified(name: string, namespace: string | null | undefined, fallback: string): string {
  const ns =
    namespace !== null && namespace !== undefined && namespace.length > 0 ? namespace : fallback;
  return ns.length > 0 ? `${ns}/${name}` : name;
}

/** What is read, in the words of its own options — and the namespace it is in, when it has one. */
function sourceParts(
  source: RestoreSourceBody | undefined,
  dest: string,
): { parts: Part[]; namespace: string | undefined } {
  if (source === undefined) return { parts: ["a source not chosen yet"], namespace: undefined };
  if ("snapshotRef" in source) {
    const ref = source.snapshotRef;
    return {
      parts: ["snapshot ", code(qualified(ref.name, ref.namespace, dest))],
      namespace: ref.namespace ?? undefined,
    };
  }
  if ("fromPolicy" in source) {
    const ref = source.fromPolicy;
    const steps = ref.offset ?? 0;
    const asOf = ref.asOf ?? "";
    const which =
      steps > 0
        ? `the snapshot ${String(steps)} ${steps === 1 ? "step" : "steps"} before the latest`
        : "the latest snapshot";
    return {
      parts: [
        `${which} of policy `,
        code(qualified(ref.name, ref.namespace, dest)),
        ...(asOf.length > 0 ? [" as of ", code(asOf)] : []),
      ],
      namespace: ref.namespace ?? undefined,
    };
  }
  const id = source.identity;
  const path = id.sourcePath ?? "";
  const who = code(`${id.username}@${id.hostname}${path.length > 0 ? `:${path}` : ""}`);
  const manifest = id.snapshotId ?? "";
  return {
    parts:
      manifest.length > 0
        ? ["kopia snapshot ", code(manifest), " of ", who]
        : ["the newest snapshot of ", who],
    namespace: undefined,
  };
}

/**
 * Exactly what the restore will write where, one fact per sentence: the
 * source in full, the destination in full, every option that changes what is
 * read or written, and what happens to the files already there. A part not
 * yet answered is said to be not chosen — never left out, never guessed.
 */
export function restoreSentences(draft: RestoreDraft): Sentence[] {
  const dest = draft.namespace;
  const read = sourceParts(draft.source, dest);
  const target = draft.target;
  const claim = target === undefined ? undefined : "pvc" in target ? target.pvc : target.pvcRef;
  const into: Part[] =
    claim !== undefined && dest.length > 0
      ? [code(`${dest}/${claim.name}`)]
      : claim !== undefined
        ? ["claim ", code(claim.name), " in a namespace not chosen yet"]
        : dest.length > 0
          ? ["a claim in ", code(dest), " not named yet"]
          : ["a claim not named yet, in a namespace not chosen yet"];
  const created: Part[] =
    target !== undefined && "pvc" in target
      ? [
          ", a claim of ",
          code(target.pvc.size),
          ...(target.pvc.storageClassName != null
            ? [" (storage class ", code(target.pvc.storageClassName), ")"]
            : []),
          " the operator creates if none of that name exists",
        ]
      : [];
  const out: Sentence[] = [
    { parts: ["Restores ", ...read.parts, " into ", ...into, ...created, "."] },
  ];

  if (draft.sourcePath.length > 0) {
    out.push({ parts: ["Reads the source path ", code(draft.sourcePath), "."] });
  }
  if (draft.repository.state === "ok") {
    const { kind, name, namespace } = draft.repository.ref;
    const key =
      kind === "ClusterRepository"
        ? `${kind}/${name}`
        : `${kind}/${qualified(name, namespace, dest)}`;
    out.push({ parts: ["Reads from repository ", code(key), "."] });
  }
  if (draft.paths.length > 0) {
    const n = draft.paths.length;
    out.push({
      parts: [`Only ${String(n)} selected ${n === 1 ? "path is" : "paths are"} restored.`],
    });
  }
  if (draft.credentialProjection) {
    out.push({
      parts: [
        "The repository's Secret is copied into ",
        dest.length > 0 ? code(dest) : "the restore's namespace",
        ".",
      ],
    });
  }
  out.push(
    draft.overwrite === "yes"
      ? { parts: ["Existing files are overwritten."], strong: true }
      : draft.overwrite === "no"
        ? { parts: ["Existing files are left alone."] }
        : { parts: ["Whether existing files are overwritten is not answered yet."] },
  );
  if (read.namespace !== undefined && dest.length > 0 && read.namespace !== dest) {
    out.push({
      parts: [
        "The source is in ",
        code(read.namespace),
        " and the restore writes into ",
        code(dest),
        ": a different namespace.",
      ],
      strong: true,
    });
  }
  return out;
}

/** The sentences as plain text, for a test or a title. */
export function sentencesText(sentences: readonly Sentence[]): string {
  return sentences
    .map((s) => s.parts.map((part) => (typeof part === "string" ? part : part.code)).join(""))
    .join(" ");
}
