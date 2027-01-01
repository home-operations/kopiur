import { PickerField } from "../PickerField";
import { Field } from "./fields";
import type { RestoreAnswers } from "./restoreAnswers";
import { type SourceInputs, type SourceKind, refValue, splitRef } from "./restoreBody";
import { PolicyRefField, SnapshotRefField } from "./restorePickers";

/** What a group of the restore form's fields is handed. */
export interface RestoreFieldsProps {
  fieldId: string;
  answers: RestoreAnswers;
  /** Apply an edit, computed from the answers as they are when it lands. */
  update: (change: (prev: RestoreAnswers) => Partial<RestoreAnswers>) => void;
}

/** The three sources the wire type allows, in the words of someone restoring. */
const SOURCES: readonly { value: SourceKind; label: string }[] = [
  { value: "snapshotRef", label: "A snapshot" },
  { value: "fromPolicy", label: "The latest snapshot of a policy" },
  { value: "identity", label: "A kopia identity" },
];

function isSourceKind(value: string): value is SourceKind {
  return SOURCES.some((source) => source.value === value);
}

/**
 * The restore form's first question: what to restore from. A `Snapshot` is
 * picked from the list, a policy likewise (its latest snapshot is used), and
 * a kopia identity — `user@host`, for snapshots this operator did not take —
 * is typed, because nothing lists those. Each source keeps its own answers,
 * so switching away and back loses nothing.
 *
 * A picked snapshot or policy carries its namespace, and the field shows it
 * (`namespace/name`). Until the reader chooses where to restore, the
 * destination is that namespace and follows every pick — the claim is almost
 * always beside what was backed up, and a destination left over from an
 * earlier pick is how one namespace's data lands in another's claim. Once
 * chosen it stays, and the form says when the two differ (`RestoreSummary`).
 *
 * The optional refinements of a source (a policy's step back, an identity's
 * path) are with the other rare fields, in `RestoreAdvancedFields`.
 */
export function RestoreSourceFields({
  fieldId,
  answers,
  update,
  kindFixed = false,
}: RestoreFieldsProps & {
  /**
   * The form was opened on a snapshot: the other kinds of source are not
   * offered, only which snapshot (already chosen, still changeable).
   */
  kindFixed?: boolean | undefined;
}) {
  const { source } = answers;
  const typed = (key: keyof SourceInputs) => (value: string) => {
    update((prev) => ({ source: { ...prev.source, [key]: value } }));
  };
  /** A picked `namespace/name`, into the two inputs of its source. */
  const picked = (name: keyof SourceInputs, namespace: keyof SourceInputs) => (value: string) => {
    const ref = splitRef(value);
    update((prev) => ({
      // A destination nobody chose follows this pick (`applyEdit`).
      source: { ...prev.source, [name]: ref.name, [namespace]: ref.namespace },
    }));
  };
  return (
    <>
      {kindFixed ? null : (
        <PickerField
          id={`${fieldId}-src`}
          label="Restore from"
          value={answers.sourceKind}
          onChange={(value) => {
            if (isSourceKind(value)) update(() => ({ sourceKind: value }));
          }}
          options={SOURCES}
          strategy="fixed"
        />
      )}

      {answers.sourceKind === "snapshotRef" ? (
        <SnapshotRefField
          id={`${fieldId}-snap`}
          label="Snapshot"
          placeholder="Choose a snapshot"
          value={refValue(source.snapshotName, source.snapshotNamespace)}
          onChange={picked("snapshotName", "snapshotNamespace")}
        />
      ) : null}

      {answers.sourceKind === "fromPolicy" ? (
        <PolicyRefField
          id={`${fieldId}-pol`}
          label="Policy"
          placeholder="Choose a policy"
          value={refValue(source.policyName, source.policyNamespace)}
          onChange={picked("policyName", "policyNamespace")}
        />
      ) : null}

      {answers.sourceKind === "identity" ? (
        <>
          <Field
            id={`${fieldId}-user`}
            label="Kopia username"
            value={source.username}
            set={typed("username")}
          />
          <Field
            id={`${fieldId}-host`}
            label="Kopia hostname"
            value={source.hostname}
            set={typed("hostname")}
          />
          <span className="controls__hint">
            Give the identity as kopia recorded it, with its path under Advanced. Behind a kopia
            server it can be the server login&apos;s: a snapshot&apos;s drawer then shows it as
            &ldquo;Recorded as&rdquo;.
          </span>
        </>
      ) : null}
    </>
  );
}
