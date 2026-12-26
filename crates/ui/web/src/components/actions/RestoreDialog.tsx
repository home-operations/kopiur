import { ArchiveRestore } from "lucide-react";
import { useId, useState } from "react";

import { useCreateRestore } from "../../api/hooks";
import type { RestoreBody } from "../../api/types";
import { PickerField } from "../PickerField";
import { NamespaceField } from "../ResourceFields";
import { useCapabilityReason } from "../useCapabilityReason";
import { ActionPanel } from "./ActionPanel";
import { Field, Radio } from "./fields";
import {
  blockedReason,
  buildRepository,
  buildSource,
  buildTarget,
  type OverwriteChoice,
  type SourceInputs,
  type SourceKind,
  sourceProblem,
  splitPaths,
  type TargetInputs,
  type TargetKind,
} from "./restoreBody";
import { RestoreSourceFields } from "./RestoreSourceFields";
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
 * the confirm button is blocked until one is chosen, and the confirmation
 * names the field (addenda item 23). The target still matters and is still
 * said — a claim the operator creates has nothing in it to lose — but it is
 * said as context for the lever, not as the lever.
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
   * `createRestores` is reviewed here (addenda item 17).
   */
  namespace: string;
  /** Pre-fill a `snapshotRef` source, for a button on a snapshot's own page. */
  snapshot?: { namespace: string; name: string } | undefined;
  open?: boolean | undefined;
  onOpenChange?: ((open: boolean) => void) | undefined;
}

/** The source fields as the dialog opens them: empty, but for a snapshot it was opened on. */
function blankSource(snapshot: RestoreDialogProps["snapshot"]): SourceInputs {
  return {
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
  };
}

const BLANK_TARGET: TargetInputs = { claimName: "", newClaimName: "", storageClass: "", size: "" };

export function RestoreDialog({ namespace, snapshot, open, onOpenChange }: RestoreDialogProps) {
  const fieldId = useId();
  const reason = useCapabilityReason(namespace, "createRestores");

  const [sourceKind, setSourceKind] = useState<SourceKind>("snapshotRef");
  const [sourceInputs, setSourceInputs] = useState<SourceInputs>(() => blankSource(snapshot));

  const [targetKind, setTargetKind] = useState<TargetKind>("pvcRef");
  const [targetInputs, setTargetInputs] = useState<TargetInputs>(BLANK_TARGET);

  const [overwrite, setOverwrite] = useState<OverwriteChoice>("");
  const [projectCredentials, setProjectCredentials] = useState(false);
  const [restoreName, setRestoreName] = useState("");
  const [sourcePath, setSourcePath] = useState("");
  const [pathLines, setPathLines] = useState("");
  const [repositoryKind, setRepositoryKind] = useState("");
  const [repositoryName, setRepositoryName] = useState("");
  const [repositoryNamespace, setRepositoryNamespace] = useState("");

  /** Back to how the dialog opens: every answer forgotten, `overwrite` unanswered. */
  const reset = () => {
    setSourceKind("snapshotRef");
    setSourceInputs(blankSource(snapshot));
    setTargetKind("pvcRef");
    setTargetInputs(BLANK_TARGET);
    setOverwrite("");
    setProjectCredentials(false);
    setRestoreName("");
    setSourcePath("");
    setPathLines("");
    setRepositoryKind("");
    setRepositoryName("");
    setRepositoryNamespace("");
  };

  const submission = useSubmission<RestoreBody>(reset, () => {
    setOverwrite("");
  });
  const restore = useCreateRestore({ onAccepted: submission.accepted });
  /** An edit: whatever is in flight no longer owns the form. */
  const edit =
    <A extends unknown[]>(set: (...args: A) => void) =>
    (...args: A) => {
      submission.touched();
      set(...args);
    };

  const source = buildSource(sourceKind, sourceInputs);
  const target = buildTarget(targetKind, targetInputs);
  const repository = buildRepository(repositoryKind, repositoryName, repositoryNamespace);
  // `sourcePath` is meaningless for a snapshotRef and the handler refuses it,
  // so it is never carried into the body from a stale input.
  const selector = sourceKind === "snapshotRef" ? "" : sourcePath.trim();
  const paths = splitPaths(pathLines);

  const body: RestoreBody | undefined =
    source === undefined || target === undefined || overwrite === ""
      ? undefined
      : {
          namespace,
          source,
          target,
          overwrite: overwrite === "yes",
          ...(restoreName.trim().length > 0 ? { name: restoreName.trim() } : {}),
          ...(selector.length > 0 ? { sourcePath: selector } : {}),
          ...(paths.length > 0 ? { paths } : {}),
          ...(repository !== undefined ? { repository } : {}),
          ...(projectCredentials ? { credentialProjection: true } : {}),
        };

  return (
    <ActionPanel
      label="Restore"
      icon={ArchiveRestore}
      // A long form: it opens in the page, where it can be read at length.
      presentation="inline"
      variant="danger"
      disabledReason={reason}
      confirmLabel="Create the restore"
      blockedReason={
        // An answer that cannot be sent is named before one that is missing.
        sourceProblem(sourceKind, sourceInputs) ??
        blockedReason(source, target, overwrite, repositoryKind, repositoryName)
      }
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
      <p>
        This creates a <span className="mono">Restore</span> in{" "}
        <span className="mono">{namespace}</span>. The operator runs it in a mover Job; the
        restore&apos;s page shows the outcome.
      </p>

      <RestoreSourceFields
        fieldId={fieldId}
        namespace={namespace}
        kind={sourceKind}
        onKind={edit(setSourceKind)}
        inputs={sourceInputs}
        setInputs={edit(setSourceInputs)}
      />

      <RestoreTargetFields
        fieldId={fieldId}
        namespace={namespace}
        kind={targetKind}
        onKind={edit(setTargetKind)}
        inputs={targetInputs}
        setInputs={edit(setTargetInputs)}
        overwrite={overwrite}
        onOverwrite={(answer) => {
          // The costly question itself, answered again: this answer is kept.
          submission.touched(true);
          setOverwrite(answer);
        }}
      />

      <div className="controls__field">
        <label htmlFor={`${fieldId}-paths`}>Only these paths (optional, one per line)</label>
        <textarea
          id={`${fieldId}-paths`}
          className="controls__input"
          rows={3}
          value={pathLines}
          placeholder={"docs/report.odt\nmusic/album"}
          onChange={(event) => {
            edit(setPathLines)(event.target.value);
          }}
        />
        <p className="action__note">
          Relative to the snapshot root. Each file or directory is restored to the same place in the
          target and nothing else is touched. Leave empty to restore the whole snapshot.
        </p>
      </div>

      {sourceKind === "snapshotRef" ? (
        <p className="action__note">
          A source path cannot be chosen for this source: the <span className="mono">Snapshot</span>{" "}
          is already one kopia source. Use a policy or identity source to pick a path.
        </p>
      ) : (
        <Field
          id={`${fieldId}-spath`}
          label="Source path (optional)"
          value={sourcePath}
          set={edit(setSourcePath)}
          placeholder="/pvc/data"
        />
      )}

      <PickerField
        id={`${fieldId}-repo-kind`}
        label="Repository (optional)"
        value={repositoryKind}
        onChange={edit(setRepositoryKind)}
        options={[
          { value: "Repository", label: "Repository" },
          { value: "ClusterRepository", label: "ClusterRepository" },
        ]}
        emptyLabel="Infer it from the source"
        strategy="fixed"
      />
      {repositoryKind.length > 0 ? (
        <>
          <Field
            id={`${fieldId}-repo-name`}
            label="Repository name"
            value={repositoryName}
            set={edit(setRepositoryName)}
          />
          {repositoryKind === "Repository" ? (
            <NamespaceField
              id={`${fieldId}-repo-ns`}
              label="Repository namespace"
              value={repositoryNamespace}
              onChange={edit(setRepositoryNamespace)}
              emptyLabel={`${namespace} (the restore's)`}
            />
          ) : null}
        </>
      ) : null}

      <fieldset className="action__choice">
        <legend>Repository credentials</legend>
        <p className="action__note">
          The mover reads the repository with its credential <span className="mono">Secret</span>,
          which it can only load from <span className="mono">{namespace}</span>. This is{" "}
          <span className="mono">spec.credentialProjection.enabled</span>.
        </p>
        <Radio
          id={`${fieldId}-creds-here`}
          group={`${fieldId}-creds`}
          checked={!projectCredentials}
          onPick={() => {
            edit(setProjectCredentials)(false);
          }}
        >
          Use the <span className="mono">Secret</span> already in{" "}
          <span className="mono">{namespace}</span>.
        </Radio>
        <Radio
          id={`${fieldId}-creds-copy`}
          group={`${fieldId}-creds`}
          checked={projectCredentials}
          onPick={() => {
            edit(setProjectCredentials)(true);
          }}
        >
          Copy the repository&apos;s <span className="mono">Secret</span> into{" "}
          <span className="mono">{namespace}</span> for this restore. A{" "}
          <span className="mono">ClusterRepository</span> must allow it with{" "}
          <span className="mono">spec.credentialProjection.allowed</span>.
        </Radio>
      </fieldset>

      <Field
        id={`${fieldId}-name`}
        label="Restore name (optional)"
        value={restoreName}
        set={edit(setRestoreName)}
        placeholder="the server generates one"
      />
    </ActionPanel>
  );
}
