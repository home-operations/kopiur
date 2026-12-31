import { Field, Radio } from "./fields";
import { REPOSITORY_PROBLEM, type SourceInputs, sourceProblem } from "./restoreBody";
import { RepositoryRefField } from "./restorePickers";
import type { RestoreFieldsProps } from "./RestoreSourceFields";

/**
 * The restore form's rare fields, behind its closed Advanced section: the
 * optional refinements of the chosen source and target, a path selection,
 * the repository when it cannot be inferred, how the mover gets the
 * repository's credentials, and the restore's name.
 *
 * None of them is needed for the common restore, and none is asked: each has
 * an honest "leave it" (empty, or the CRD's default). The section says how
 * many are set while it is closed (`advancedSet`), and the dialog holds it
 * open while one of them has an error.
 *
 * `sourcePath` picks which of a repository's kopia source paths to READ, for
 * a policy that backs up several claims. A `snapshotRef` is already one
 * source and the server refuses the combination, so the field is not offered
 * for it.
 */
export function RestoreAdvancedFields({
  fieldId,
  answers,
  update,
  namespace,
  repositoryInvalid,
}: RestoreFieldsProps & {
  /** The restore's namespace; empty while unchosen. */
  namespace: string;
  /** The repository field holds text that names no repository. */
  repositoryInvalid: boolean;
}) {
  const { source, sourceKind, targetKind } = answers;
  const typedSource = (key: keyof SourceInputs) => (value: string) => {
    update((prev) => ({ source: { ...prev.source, [key]: value } }));
  };
  const where =
    namespace.length > 0 ? <span className="mono">{namespace}</span> : "the restore's namespace";
  return (
    <>
      {sourceKind === "fromPolicy" ? (
        <div className="restore-form__pair">
          <Field
            id={`${fieldId}-asof`}
            label="As of (optional)"
            value={source.asOf}
            set={typedSource("asOf")}
            placeholder="2026-09-08T02:00:00Z"
          />
          <Field
            id={`${fieldId}-offset`}
            label="Steps back (optional)"
            value={source.offset}
            set={typedSource("offset")}
            placeholder="0 is the latest"
            problem={sourceProblem(sourceKind, source)}
          />
        </div>
      ) : null}

      {sourceKind === "identity" ? (
        <div className="restore-form__pair">
          <Field
            id={`${fieldId}-ipath`}
            label="Identity path (optional)"
            value={source.identityPath}
            set={typedSource("identityPath")}
            placeholder="/data"
          />
          <Field
            id={`${fieldId}-manifest`}
            label="Kopia manifest ID (optional)"
            value={source.snapshotId}
            set={typedSource("snapshotId")}
            placeholder="the newest match"
          />
        </div>
      ) : null}

      {targetKind === "pvc" ? (
        <Field
          id={`${fieldId}-sc`}
          label="Storage class (optional)"
          value={answers.target.storageClass}
          set={(value) => {
            update((prev) => ({ target: { ...prev.target, storageClass: value } }));
          }}
          placeholder="the cluster default"
        />
      ) : null}

      <div className="controls__field">
        <label htmlFor={`${fieldId}-paths`}>Only these paths (optional, one per line)</label>
        <textarea
          id={`${fieldId}-paths`}
          className="controls__input"
          rows={3}
          value={answers.pathLines}
          placeholder={"docs/report.odt\nmusic/album"}
          aria-describedby={`${fieldId}-paths-note`}
          onChange={(event) => {
            const pathLines = event.target.value;
            update(() => ({ pathLines }));
          }}
        />
        <span className="controls__hint" id={`${fieldId}-paths-note`}>
          Relative to the snapshot root. Each is restored to the same place in the target and
          nothing else is touched. Empty restores the whole snapshot.
        </span>
      </div>

      {sourceKind === "snapshotRef" ? null : (
        <Field
          id={`${fieldId}-spath`}
          label="Source path (optional)"
          value={answers.sourcePath}
          set={(sourcePath) => {
            update(() => ({ sourcePath }));
          }}
          placeholder="/pvc/data"
        />
      )}

      <div className="restore-form__stack">
        <RepositoryRefField
          id={`${fieldId}-repo`}
          label="Repository"
          value={answers.repository}
          onChange={(repository) => {
            update(() => ({ repository }));
          }}
          emptyLabel="Infer it from the source"
        />
        {repositoryInvalid ? (
          <span className="controls__hint" data-invalid="true" role="alert">
            {REPOSITORY_PROBLEM}
          </span>
        ) : null}
      </div>

      <fieldset className="action__choice">
        <legend>Repository credentials</legend>
        <Radio
          id={`${fieldId}-creds-here`}
          group={`${fieldId}-creds`}
          checked={!answers.projectCredentials}
          onPick={() => {
            update(() => ({ projectCredentials: false }));
          }}
        >
          Use the <span className="mono">Secret</span> already in {where}.
        </Radio>
        <Radio
          id={`${fieldId}-creds-copy`}
          group={`${fieldId}-creds`}
          checked={answers.projectCredentials}
          onPick={() => {
            update(() => ({ projectCredentials: true }));
          }}
        >
          Copy the repository&apos;s <span className="mono">Secret</span> into {where} for this
          restore. A <span className="mono">ClusterRepository</span> must allow it with{" "}
          <span className="mono">spec.credentialProjection.allowed</span>.
        </Radio>
      </fieldset>

      <Field
        id={`${fieldId}-name`}
        label="Restore name (optional)"
        value={answers.restoreName}
        set={(restoreName) => {
          update(() => ({ restoreName }));
        }}
        placeholder="the server generates one"
      />
    </>
  );
}
