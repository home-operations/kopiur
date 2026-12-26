import { Camera } from "lucide-react";
import { useId, useState } from "react";

import { useSnapshotNow } from "../../api/hooks";
import type { SnapshotNowBody } from "../../api/types";
import { useCapabilityReason } from "../useCapabilityReason";
import { repositoryName } from "../policy";
import { PickerField } from "../PickerField";
import { ActionPanel } from "./ActionPanel";
import { Field, type PinAnswer, PinChoice } from "./fields";
import { useSubmission } from "./useSubmission";

/**
 * Take a snapshot now, under an existing `SnapshotPolicy`.
 *
 * The policy is the recipe and this is one invocation of it: the server reads
 * the policy live and mints the same fan-out cells a schedule slot would, so
 * a multi-repository or `pvcSelector` policy creates several `Snapshot`
 * resources from one click. `201` with every one of them, which the receipt
 * names.
 *
 * # `pin` is asked, never assumed
 *
 * `SnapshotNowBody.pin` is a required boolean, and the consequence of `true`
 * is **permanent**: the kopia manifest carries a retention pin and GFS
 * pruning skips it for good. A checkbox that starts unticked is a default; a
 * checkbox that starts ticked is worse. So it is an unanswered pair of radios
 * and the confirm button is blocked, with the reason, until one is chosen
 * (addenda item 23).
 *
 * The same reasoning empties the form once a snapshot is accepted: the next
 * "Snapshot now" is a different snapshot, and inheriting "pin it" from the
 * last one would be a default by another name. A refused one keeps what was
 * entered, so it can be corrected and sent again. The form empties at the
 * moment of acceptance, and only for the submission that was accepted
 * (`useSubmission`).
 *
 * # What is deliberately not on the form
 *
 * `tags` is sent empty. The field is required on the wire and takes kopia
 * `(key, value)` pairs that become part of what the snapshot is addressed by;
 * an editor for them is a screen of its own, and an empty list is the honest
 * "none" rather than a guess. `deletionPolicy` is not offered at all — the
 * handler leaves it `None` on purpose so the operator's origin-aware default
 * decides the kopia object's fate, and a form that overrode it would be
 * choosing for a snapshot nobody has looked at yet.
 */
export interface SnapshotNowDialogProps {
  /** The policy's namespace — also the `Snapshot`'s, and the review's. */
  namespace: string;
  /** `metadata.name` of the `SnapshotPolicy`. */
  policy: string;
  /**
   * The repositories the policy writes into, as `PolicyRow.repositories`
   * spells them (`Repository/ns/name`). A select appears when there is more
   * than one, because that is exactly when the fan-out can be narrowed.
   */
  repositories?: readonly string[] | undefined;
  /**
   * Refuse the trigger for a reason of the caller's — a snapshot row that
   * names no policy, say. Wins over the capability refusal: it is the one the
   * reader can act on.
   */
  disabledReason?: string | undefined;
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
}

export function SnapshotNowDialog({
  namespace,
  policy,
  repositories = [],
  disabledReason,
  open,
  onOpenChange,
}: SnapshotNowDialogProps) {
  const fieldId = useId();
  const [pin, setPin] = useState<PinAnswer>("");
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [repository, setRepository] = useState("");
  const submission = useSubmission<SnapshotNowBody>(
    () => {
      setPin("");
      setName("");
      setDescription("");
      setRepository("");
    },
    () => {
      setPin("");
    },
  );
  /** An edit: whatever is in flight no longer owns the form. `costly` for the pin answer itself. */
  const edit =
    <T,>(set: (value: T) => void, costly = false) =>
    (value: T) => {
      submission.touched(costly);
      set(value);
    };
  const snapshotNow = useSnapshotNow({ onAccepted: submission.accepted });
  const reason = useCapabilityReason(namespace, "createSnapshots");

  const choices = repositories.map(repositoryName);
  const multi = choices.length > 1;
  // The policy is re-read under an open form, and its repositories can change.
  // A choice that is no longer one of them must not be sent — and must not be
  // dropped either, which would widen "only nas" to "every repository".
  const stale = repository.length > 0 && !choices.includes(repository);

  const body: SnapshotNowBody = {
    namespace,
    policy,
    tags: [],
    pin: pin === "pin",
    ...(name.trim().length > 0 ? { name: name.trim() } : {}),
    ...(description.trim().length > 0 ? { description: description.trim() } : {}),
    ...(multi && repository.length > 0 ? { repository } : {}),
  };

  return (
    <ActionPanel
      label="Snapshot now"
      icon={Camera}
      disabledReason={disabledReason ?? reason}
      confirmLabel="Take the snapshot"
      blockedReason={
        pin === ""
          ? "Say whether this snapshot may be pruned. Pinning is permanent, so choose it explicitly."
          : stale
            ? `${repository} is no longer a repository this policy writes into. Choose again.`
            : undefined
      }
      running={snapshotNow.isPending}
      onConfirm={() => {
        submission.send(body);
        snapshotNow.mutate(body);
      }}
      open={open}
      onOpenChange={onOpenChange}
    >
      <p>
        This creates a <span className="mono">Snapshot</span> under{" "}
        <span className="mono">{policy}</span> in <span className="mono">{namespace}</span>, one per
        repository and source, like a scheduled run. The list below shows what was created, not what
        has finished.
      </p>

      <PinChoice value={pin} onChange={edit(setPin, true)} idBase={fieldId} />

      {multi || stale ? (
        <PickerField
          id={`${fieldId}-repo`}
          label="Repository"
          value={repository}
          onChange={edit(setRepository)}
          options={choices.map((choice) => ({ value: choice, label: choice }))}
          emptyLabel={`Every repository the policy names (${String(choices.length)})`}
          strategy="fixed"
        />
      ) : null}

      <Field
        id={`${fieldId}-name`}
        label="Name (optional)"
        value={name}
        set={edit(setName)}
        placeholder="the server generates one"
      />
      <Field
        id={`${fieldId}-why`}
        label="Description (optional)"
        value={description}
        set={edit(setDescription)}
        placeholder="why you took it"
      />
    </ActionPanel>
  );
}
