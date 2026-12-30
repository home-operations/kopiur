import { ArchiveRestore } from "lucide-react";
import { useId, useState } from "react";

import { useCreateRestore } from "../../api/hooks";
import type { RestoreBody } from "../../api/types";
import { Disclosure } from "../Disclosure";
import { useCapabilityReason } from "../useCapabilityReason";
import { ActionPanel } from "./ActionPanel";
import { RestoreAdvancedFields } from "./RestoreAdvancedFields";
import {
  type RestoreAnswers,
  type SnapshotTarget,
  advancedSet,
  blankAnswers,
  sourceNamespace,
} from "./restoreAnswers";
import {
  blockedReason,
  buildSource,
  buildTarget,
  repositoryFromKey,
  sourceProblem,
  splitPaths,
} from "./restoreBody";
import { DestinationNamespaceField } from "./restorePickers";
import { RestoreSourceFields } from "./RestoreSourceFields";
import { RestoreSummary } from "./RestoreSummary";
import { restoreSummary } from "./restoreSummary";
import { RestoreTargetFields } from "./RestoreTargetFields";
import { useSubmission } from "./useSubmission";

/**
 * Create a `Restore`: every source the wire type allows, every target it
 * allows, and the one field that decides whether existing data survives.
 *
 * # The destructive lever is `overwrite`, not the target
 *
 * It is tempting to read "restore into an existing PVC" as the dangerous
 * choice and "restore into a new PVC" as the safe one. That is the wrong
 * axis. `RestoreBody.overwrite` maps to `spec.options.overwriteFiles`, which
 * is the `--[no-]overwrite-files` flag the mover passes to kopia — and
 * leaving it unset emits **no flag at all**, so kopia's own default applies,
 * and kopia's default is to overwrite. An unset `overwrite` is therefore a
 * destructive `overwrite`, wearing the clothes of an unanswered question.
 *
 * So this dialog never leaves it unset: it is an unanswered pair of radios,
 * and the confirm button is blocked until one is chosen (addenda item 23).
 * The form says what each answer does to the files, not which flag carries
 * it; that mapping is this comment's to keep. An overwrite is committed with
 * the destructive button, anything else with the primary one.
 *
 * # Essentials first
 *
 * What to restore, where, and what happens to the files there are on the
 * form. Everything rare — a path selection, the repository, credentials, the
 * name, a source's refinements — is behind a closed Advanced section
 * (`RestoreAdvancedFields`) that says how many of its answers are set and is
 * held open while one of them has an error. A snapshot, a policy and a
 * namespace are picked from lists and can still be typed; a claim is typed,
 * because the console has no list of claims.
 *
 * # The namespace
 *
 * A restore is created in a namespace and writes only into a claim there. A
 * page scoped to one passes it (`namespace`) and the form does not ask. With
 * none — the console on "all namespaces", or a snapshot's drawer — the form
 * asks, starting from the snapshot it was opened on and following the
 * snapshot or policy that is picked until the reader chooses one themselves.
 * Either way the destination is on the form, and the sentence beside the
 * confirm (`RestoreSummary`) states source, destination and the overwrite
 * answer together. `createRestores` is reviewed in the destination: at the
 * trigger when the page fixed it, and at the confirm otherwise — so the form
 * opens from a snapshot in a namespace the reader may not restore into.
 *
 * # `sourcePath` is a source selector, and one source has none
 *
 * It picks which of a repository's kopia source paths to READ from, for a
 * multi-PVC policy where each member wrote its own `/pvc/<name>`. It does not
 * restore part of a snapshot. A `snapshotRef` source is already one selected
 * source, so the handler *refuses* the combination outright rather than
 * dropping the field — the input is therefore not offered for that source,
 * with the reason, instead of being sent into a 400.
 *
 * # Paths restore part of a snapshot, in place
 *
 * `paths` (one per line) becomes `spec.selection.paths`: only those files or
 * directories are restored, each to the same relative location in the target,
 * and every sibling is left alone — bring back one deleted file into a live
 * claim without touching the rest. Empty restores the whole snapshot. The
 * shape rules (relative, no `..`) are the shared validator's, so they are not
 * re-implemented here.
 *
 * # What is not offered
 *
 * `spec.target.populator` has no wire variant: a populator restore is claimed
 * by a PVC's `dataSourceRef` and is authored in Git beside that PVC, not
 * fired from a button. The missing-snapshot policy and the mover's failure
 * controls are deployment policy; the handler leaves them unset so the
 * operator's defaults apply, exactly as a bare `kubectl kopiur restore` does.
 *
 * # After it is sent
 *
 * An accepted restore empties the form: the next one is a different restore,
 * and above all its `overwrite` must be answered again rather than inherited
 * from the last. A refused one keeps every answer, so the one thing that was
 * wrong can be corrected and the rest sent as it was. The form empties at the
 * moment of acceptance, and only for the submission that was accepted — never
 * over something typed since (`useSubmission`).
 *
 * # Credentials
 *
 * `credentialProjection` is offered, because without it a restore whose
 * repository Secret lives in another namespace can never start. It starts on
 * the CRD's default (off) rather than unanswered: neither answer costs data,
 * and the wrong one parks the restore `Pending` with the fix in its condition.
 */
export interface RestoreDialogProps {
  /**
   * The namespace the `Restore` is created in — and, because a restore only
   * ever writes into its own namespace, the namespace of the target claim.
   * Omit it and the form asks: mount `<RestoreDialog />` bare on a page that
   * is showing all namespaces.
   */
  namespace?: string | undefined;
  /**
   * Open on this snapshot (a button in its drawer). Without `namespace`, the
   * form starts on the snapshot's own namespace and lets it be changed.
   */
  snapshot?: SnapshotTarget | undefined;
  /**
   * Refuse the trigger for a reason of the caller's — a snapshot that holds
   * nothing to restore. Wins over the capability refusal: it is the one the
   * reader can do nothing about here.
   */
  disabledReason?: string | undefined;
  /** `inline` (the default) for a page; `popover` from a drawer's foot. */
  presentation?: "inline" | "popover" | undefined;
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
}

/**
 * The form, remounted whenever what it is about changes: the namespace the
 * page fixed, or the snapshot it was opened on. Its answers belong to that
 * namespace and that snapshot — carried over, a claim name and an "overwrite"
 * given for `media` would be one click from being sent for `billing`. A new
 * key is a new form: closed, empty, `overwrite` unanswered.
 */
export function RestoreDialog(props: RestoreDialogProps) {
  const { namespace, snapshot } = props;
  const about = [namespace ?? "", snapshot?.namespace ?? "", snapshot?.name ?? ""].join("\u0000");
  return <RestoreForm key={about} {...props} />;
}

function RestoreForm({
  namespace: fixedNamespace,
  snapshot,
  disabledReason,
  presentation = "inline",
  open,
  onOpenChange,
}: RestoreDialogProps) {
  const fieldId = useId();
  const [answers, setAnswers] = useState<RestoreAnswers>(() => blankAnswers(snapshot));
  const [advancedOpen, setAdvancedOpen] = useState(false);

  /** Back to how the dialog opens: every answer forgotten, `overwrite` unanswered. */
  const reset = () => {
    setAnswers(blankAnswers(snapshot));
    setAdvancedOpen(false);
  };
  const submission = useSubmission<RestoreBody>(reset, () => {
    setAnswers((prev) => ({ ...prev, overwrite: "" }));
  });
  const restore = useCreateRestore({ onAccepted: submission.accepted });
  /** An edit: whatever is in flight no longer owns the form. */
  const update = (change: (prev: RestoreAnswers) => Partial<RestoreAnswers>) => {
    submission.touched();
    setAnswers((prev) => ({ ...prev, ...change(prev) }));
  };

  const namespace = (fixedNamespace ?? answers.namespace).trim();
  // A page that fixed the namespace can restore nowhere else, so its trigger
  // is refused there. Otherwise the form always opens — someone who may
  // restore only into `staging` must be able to open it from a `prod`
  // snapshot — and the permission is reviewed for the destination that is
  // chosen, holding the confirm.
  const reviewed = namespace.length > 0 ? namespace : undefined;
  const destinationReason = useCapabilityReason(reviewed, "createRestores");
  const triggerReason = fixedNamespace !== undefined ? destinationReason : undefined;

  const { sourceKind, overwrite } = answers;
  const source = buildSource(sourceKind, answers.source);
  const target = buildTarget(answers.targetKind, answers.target);
  const repository = repositoryFromKey(answers.repository);
  // `sourcePath` is meaningless for a snapshotRef and the handler refuses it,
  // so it is never carried into the body from a stale input.
  const selector = sourceKind === "snapshotRef" ? "" : answers.sourcePath.trim();
  const paths = splitPaths(answers.pathLines);
  const restoreName = answers.restoreName.trim();

  // An answer that cannot be sent is named before one that is missing.
  const invalid = sourceProblem(sourceKind, answers.source);
  const blocked =
    invalid ??
    blockedReason({ namespace, source, target, overwrite, repository }) ??
    (reviewed !== undefined ? destinationReason : undefined);
  // The fields that can hold an error are all in Advanced: it stays open
  // while one does, or the reason the confirm is held would be out of sight.
  const advancedProblem = invalid !== undefined || repository.state === "invalid";

  const body: RestoreBody | undefined =
    source === undefined || target === undefined || overwrite === "" || namespace.length === 0
      ? undefined
      : {
          namespace,
          source,
          target,
          overwrite: overwrite === "yes",
          ...(restoreName.length > 0 ? { name: restoreName } : {}),
          ...(selector.length > 0 ? { sourcePath: selector } : {}),
          ...(paths.length > 0 ? { paths } : {}),
          ...(repository.state === "ok" ? { repository: repository.ref } : {}),
          ...(answers.projectCredentials ? { credentialProjection: true } : {}),
        };
  const set = advancedSet(answers);

  return (
    <ActionPanel
      label="Restore"
      icon={ArchiveRestore}
      presentation={presentation}
      disabledReason={disabledReason ?? triggerReason}
      summary={<RestoreSummary facts={restoreSummary(answers, namespace)} namespace={namespace} />}
      confirmLabel="Create the restore"
      // Only an overwrite destroys anything: that is the one red commit.
      confirmVariant={overwrite === "yes" ? "danger" : "primary"}
      blockedReason={blocked}
      running={restore.isPending}
      onConfirm={() => {
        if (body !== undefined) {
          submission.send(body);
          restore.mutate(body);
        }
      }}
      open={open}
      onOpenChange={onOpenChange}
    >
      <div className="restore-form">
        <RestoreSourceFields
          fieldId={fieldId}
          answers={answers}
          update={update}
          kindFixed={snapshot !== undefined}
        />

        {fixedNamespace === undefined ? (
          <DestinationNamespaceField
            id={`${fieldId}-ns`}
            label="Namespace"
            value={answers.namespace}
            onChange={(value) => {
              // Chosen, it stays through later picks. Cleared, it goes back
              // to following the source.
              update((prev) =>
                value.length > 0
                  ? { namespace: value, namespaceChosen: true }
                  : { namespace: sourceNamespace(prev), namespaceChosen: false },
              );
            }}
            emptyLabel="Choose a namespace"
            hint="The restore is created here, and the claim it writes must be here too."
          />
        ) : (
          <p className="action__note">
            Restores into a claim in <span className="mono">{fixedNamespace}</span>.
          </p>
        )}

        <RestoreTargetFields
          fieldId={fieldId}
          answers={answers}
          update={update}
          onOverwrite={(answer) => {
            // The costly question itself, answered again: this answer is kept.
            submission.touched(true);
            setAnswers((prev) => ({ ...prev, overwrite: answer }));
          }}
        />

        <Disclosure
          label="Advanced"
          summary={set > 0 ? `${String(set)} set` : undefined}
          open={advancedOpen || advancedProblem}
          onOpenChange={(next) => {
            // Held open over an error: closing it would hide why the confirm is
            // blocked, and it must not fold away by itself once that is fixed.
            setAdvancedOpen(advancedProblem || next);
          }}
        >
          <RestoreAdvancedFields
            fieldId={fieldId}
            answers={answers}
            update={update}
            namespace={namespace}
            repositoryInvalid={repository.state === "invalid"}
          />
        </Disclosure>
      </div>
    </ActionPanel>
  );
}
