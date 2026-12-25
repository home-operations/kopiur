import type { Dispatch, SetStateAction } from "react";

import { NamespaceField } from "../ResourceFields";
import { Field, Radio } from "./fields";
import { type SourceInputs, type SourceKind, sourceProblem } from "./restoreBody";

/**
 * The restore form's Source question: the three sources the wire type allows
 * (a `Snapshot` by name, a policy's latest, a kopia identity) as radios, and
 * the fields of whichever is chosen. Each variant keeps its own inputs, so
 * switching away and back loses nothing typed.
 */
export function RestoreSourceFields({
  fieldId,
  namespace,
  kind,
  onKind,
  inputs,
  setInputs,
}: {
  fieldId: string;
  /** The restore's namespace — what an empty namespace field falls back to. */
  namespace: string;
  kind: SourceKind;
  onKind: (kind: SourceKind) => void;
  inputs: SourceInputs;
  setInputs: Dispatch<SetStateAction<SourceInputs>>;
}) {
  const field = (key: keyof SourceInputs) => (value: string) => {
    setInputs((prev) => ({ ...prev, [key]: value }));
  };
  return (
    <>
      <fieldset className="action__choice">
        <legend>Source</legend>
        <Radio
          id={`${fieldId}-src-snapshot`}
          group={`${fieldId}-src`}
          checked={kind === "snapshotRef"}
          onPick={() => {
            onKind("snapshotRef");
          }}
        >
          A <span className="mono">Snapshot</span> resource, by name.
        </Radio>
        <Radio
          id={`${fieldId}-src-policy`}
          group={`${fieldId}-src`}
          checked={kind === "fromPolicy"}
          onPick={() => {
            onKind("fromPolicy");
          }}
        >
          The latest snapshot a <span className="mono">SnapshotPolicy</span> produced, optionally
          stepped back in time.
        </Radio>
        <Radio
          id={`${fieldId}-src-identity`}
          group={`${fieldId}-src`}
          checked={kind === "identity"}
          onPick={() => {
            onKind("identity");
          }}
        >
          A kopia identity — <span className="mono">user@host:/path</span> — including snapshots
          this operator did not take.
        </Radio>
      </fieldset>

      {kind === "snapshotRef" ? (
        <>
          <Field
            id={`${fieldId}-snap`}
            label="Snapshot name"
            value={inputs.snapshotName}
            set={field("snapshotName")}
          />
          <NamespaceField
            id={`${fieldId}-snap-ns`}
            label="Snapshot namespace"
            value={inputs.snapshotNamespace}
            onChange={field("snapshotNamespace")}
            emptyLabel={`${namespace} (the restore's)`}
          />
        </>
      ) : null}

      {kind === "fromPolicy" ? (
        <>
          <Field
            id={`${fieldId}-pol`}
            label="Policy name"
            value={inputs.policyName}
            set={field("policyName")}
          />
          <NamespaceField
            id={`${fieldId}-pol-ns`}
            label="Policy namespace"
            value={inputs.policyNamespace}
            onChange={field("policyNamespace")}
            emptyLabel={`${namespace} (the restore's)`}
          />
          <Field
            id={`${fieldId}-asof`}
            label="As of (optional)"
            value={inputs.asOf}
            set={field("asOf")}
            placeholder="2026-09-08T02:00:00Z"
          />
          <Field
            id={`${fieldId}-offset`}
            label="Steps back (optional)"
            value={inputs.offset}
            set={field("offset")}
            placeholder="0 is the latest"
            problem={sourceProblem(kind, inputs)}
          />
        </>
      ) : null}

      {kind === "identity" ? (
        <>
          <Field
            id={`${fieldId}-user`}
            label="Kopia username"
            value={inputs.username}
            set={field("username")}
          />
          <Field
            id={`${fieldId}-host`}
            label="Kopia hostname"
            value={inputs.hostname}
            set={field("hostname")}
          />
          <Field
            id={`${fieldId}-ipath`}
            label="Source path (optional)"
            value={inputs.identityPath}
            set={field("identityPath")}
            placeholder="/data"
          />
          <Field
            id={`${fieldId}-manifest`}
            label="Kopia manifest ID (optional)"
            value={inputs.snapshotId}
            set={field("snapshotId")}
            placeholder="the newest match"
          />
        </>
      ) : null}
    </>
  );
}
