import type { Dispatch, SetStateAction } from "react";

import { Field, Radio } from "./fields";
import type { OverwriteChoice, TargetInputs, TargetKind } from "./restoreBody";

/**
 * The restore form's Target question and the overwrite lever beside it: an
 * existing claim or a new one the operator creates, then what happens to the
 * files already there. The overwrite pair starts unanswered and stays that way
 * until someone picks — see `RestoreDialog` for why unset is not neutral.
 */
export function RestoreTargetFields({
  fieldId,
  namespace,
  kind,
  onKind,
  inputs,
  setInputs,
  overwrite,
  onOverwrite,
}: {
  fieldId: string;
  /** The restore's namespace, which is also the target claim's. */
  namespace: string;
  kind: TargetKind;
  onKind: (kind: TargetKind) => void;
  inputs: TargetInputs;
  setInputs: Dispatch<SetStateAction<TargetInputs>>;
  overwrite: OverwriteChoice;
  onOverwrite: (choice: OverwriteChoice) => void;
}) {
  const field = (key: keyof TargetInputs) => (value: string) => {
    setInputs((prev) => ({ ...prev, [key]: value }));
  };
  return (
    <>
      <fieldset className="action__choice">
        <legend>Target</legend>
        <Radio
          id={`${fieldId}-tgt-ref`}
          group={`${fieldId}-tgt`}
          checked={kind === "pvcRef"}
          onPick={() => {
            onKind("pvcRef");
          }}
        >
          An existing <span className="mono">PersistentVolumeClaim</span> in{" "}
          <span className="mono">{namespace}</span>. The overwrite setting below decides what
          happens to its current files.
        </Radio>
        <Radio
          id={`${fieldId}-tgt-new`}
          group={`${fieldId}-tgt`}
          checked={kind === "pvc"}
          onPick={() => {
            onKind("pvc");
          }}
        >
          A new claim the operator creates for this restore, so nothing can be lost.
        </Radio>
      </fieldset>

      {kind === "pvcRef" ? (
        <Field
          id={`${fieldId}-claim`}
          label="Claim name"
          value={inputs.claimName}
          set={field("claimName")}
        />
      ) : (
        <>
          <Field
            id={`${fieldId}-newclaim`}
            label="New claim name"
            value={inputs.newClaimName}
            set={field("newClaimName")}
          />
          <Field
            id={`${fieldId}-size`}
            label="Size"
            value={inputs.size}
            set={field("size")}
            placeholder="10Gi"
          />
          <Field
            id={`${fieldId}-sc`}
            label="Storage class (optional)"
            value={inputs.storageClass}
            set={field("storageClass")}
            placeholder="the cluster default"
          />
        </>
      )}

      <fieldset className="action__choice">
        <legend>Overwrite existing files</legend>
        <p className="action__note">
          This is <span className="mono">overwrite</span>, which becomes{" "}
          <span className="mono">spec.options.overwriteFiles</span> and then kopia&apos;s{" "}
          <span className="mono">--[no-]overwrite-files</span>. Unset means kopia&apos;s default,
          which overwrites, so this dialog always sends a choice.
        </p>
        <Radio
          id={`${fieldId}-ow-no`}
          group={`${fieldId}-ow`}
          checked={overwrite === "no"}
          onPick={() => {
            onOverwrite("no");
          }}
        >
          Leave existing files alone.
        </Radio>
        <Radio
          id={`${fieldId}-ow-yes`}
          group={`${fieldId}-ow`}
          danger
          checked={overwrite === "yes"}
          onPick={() => {
            onOverwrite("yes");
          }}
        >
          Overwrite them. Files from the snapshot replace the ones at the target, and{" "}
          <strong>what is there now is gone</strong>.
        </Radio>
      </fieldset>
    </>
  );
}
