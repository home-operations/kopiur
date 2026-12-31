import { PickerField } from "../PickerField";
import { Field, Radio } from "./fields";
import type { TargetInputs, TargetKind } from "./restoreBody";
import type { RestoreFieldsProps } from "./RestoreSourceFields";

/** Where a restore can land. Not the costly choice: that is `overwrite`, below it. */
const TARGETS: readonly { value: TargetKind; label: string }[] = [
  { value: "pvcRef", label: "An existing claim" },
  { value: "pvc", label: "A new claim" },
];

/**
 * The restore form's Target question and the overwrite lever beside it: an
 * existing claim or a new one the operator creates, then what happens to the
 * files already there.
 *
 * A claim's name is typed: the console has no list of
 * `PersistentVolumeClaim`s to pick from. That is also why "a new claim" is
 * not promised to be empty: the console cannot see whether one of that name
 * exists, and when it does the controller writes into it in place
 * (`crates/controller/src/restore/target_pvc.rs`).
 *
 * The overwrite pair starts unanswered and stays that way until someone
 * picks — see `RestoreDialog` for why unset is not neutral. `onOverwrite` is
 * separate from `update` because answering it is the one edit that keeps the
 * answer through an acceptance in flight (`useSubmission`).
 */
export function RestoreTargetFields({
  fieldId,
  answers,
  update,
  onOverwrite,
}: RestoreFieldsProps & {
  onOverwrite: (choice: "yes" | "no") => void;
}) {
  const { target, targetKind, overwrite } = answers;
  const typed = (key: keyof TargetInputs) => (value: string) => {
    update((prev) => ({ target: { ...prev.target, [key]: value } }));
  };
  return (
    <>
      <PickerField
        id={`${fieldId}-tgt`}
        label="Restore into"
        value={targetKind}
        onChange={(value) => {
          if (value === "pvcRef" || value === "pvc") update(() => ({ targetKind: value }));
        }}
        options={TARGETS}
        hint={
          targetKind === "pvc"
            ? "The operator creates it for this restore. If a claim with this name already exists, the restore writes into it, and the answer below applies to its files."
            : undefined
        }
        strategy="fixed"
      />

      {targetKind === "pvcRef" ? (
        <Field
          id={`${fieldId}-claim`}
          label="Claim name"
          value={target.claimName}
          set={typed("claimName")}
        />
      ) : (
        <div className="restore-form__pair">
          <Field
            id={`${fieldId}-newclaim`}
            label="New claim name"
            value={target.newClaimName}
            set={typed("newClaimName")}
          />
          <Field
            id={`${fieldId}-size`}
            label="Size"
            value={target.size}
            set={typed("size")}
            placeholder="10Gi"
          />
        </div>
      )}

      <fieldset className="action__choice">
        <legend>Files already at the target</legend>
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
