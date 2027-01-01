//! The backup itself: apply the resolved kopia policy, then `snapshot create`
//! from a filesystem path or a workload-pod stream.

use kopiur_kopia::{Route, WriteSession};
use tracing::{info, warn};

use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::status::StatusUpdate;
use kopiur_mover::workspec::{MoverWorkSpec, SnapshotOp};

use crate::flow::kopia;

/// The [`Operation::Snapshot`] arm of `run_operation`: apply the resolved
/// kopia policy, create the snapshot (filesystem or stream), and map the
/// outcome to the terminal status update.
pub(crate) async fn run_snapshot<R: Route>(
    client: &WriteSession<R>,
    spec: &MoverWorkSpec,
    op: &SnapshotOp,
) -> Result<StatusUpdate> {
    // Record the snapshot under the operator-resolved identity
    // (`username@hostname:sourcePath`), not the mover pod's ambient
    // user/host — ADR §4.2. The catalog, retention, and restore paths
    // all key on this identity.
    let id = &spec.identity;
    let override_source = id.source_spec();
    let identity_scope = format!("{}@{}", id.username, id.hostname);
    // Apply the resolved kopia policy knobs (compression / never-compress
    // / ignore rules / ignore-cache-dirs / backup-side error handling / upload
    // parallelism / extraArgs) against this snapshot's source identity BEFORE
    // creating the snapshot, so SnapshotPolicy.spec.{compression,files,
    // errorHandling,upload,extraArgs} actually reach kopia (ADR-0005 §13(b)/§13(f),
    // ADR-0004 §4b).
    //
    // kopia rejects `--max-parallel-snapshots` on a path-scoped policy
    // ("only global, username@hostname or @hostname"), so that one knob
    // is folded into the identity-scope policy_set below instead of the
    // path-scoped one (the policy_knobs e2e regression).
    let scopes = op.policy.scope_plan();
    // The path scope is REPLACED, every run, even when the spec is
    // empty: kopia stores the policy and `policy set` only adds to it,
    // so a rule or knob dropped from the spec would otherwise stay in
    // force (#681). Kopiur owns this scope outright: it is per source,
    // and nothing else in Kopiur writes it.
    client
        .policy_replace(&override_source, &scopes.path)
        .await
        .map_err(kopia(KopiaOp::PolicyReplace))?;
    // The identity-scoped `policy set` ALWAYS runs too: it carries the
    // mandatory `KOPIA_KEEP_MAX` retention pin (see its doc comment).
    // kopia's `snapshot create` unconditionally applies the source's OWN
    // retention policy after every create, so an unset identity policy
    // would otherwise fall back to kopia's defaults (keep-latest 10, …),
    // silently deleting manifests a Kopiur `Snapshot` CR still
    // references. It is written, never replaced: that scope can hold
    // settings Kopiur does not own.
    client
        .policy_set(&identity_scope, &scopes.identity)
        .await
        .map_err(kopia(KopiaOp::PolicySet))?;
    // Captured before the create so an `Unchanged` run can still report a
    // real duration — kopia hashes the whole tree even when it decides
    // not to write a manifest, so this is not free and is worth showing.
    let started_at = chrono::Utc::now();
    // Exhaustive: where the bytes come from decides the whole execution.
    // A filesystem run walks the mounted path; a stream run execs a command
    // in a workload pod and pipes its stdout in. A new input kind cannot
    // compile until it is given one.
    let outcome = match kopiur_mover::workspec::snapshot_input(op) {
        kopiur_mover::workspec::SnapshotInput::Filesystem => client
            .snapshot_create_outcome_with(
                &op.source_path,
                &op.tags,
                Some(&override_source),
                &op.create_options(),
            )
            .await
            .map_err(kopia(KopiaOp::SnapshotCreate))?,
        kopiur_mover::workspec::SnapshotInput::Stream(producer) => {
            // `exec_client`, not `try_default`: kube's inferred 295 s
            // `write_timeout` is a PER-WRITE connection timeout that would
            // tear down a long exec (#451).
            let kube_client = kopiur_mover::stream::exec_client().await?;
            // `failure` is how the producer's verdict escapes the closure:
            // the kopia runner only learns Commit/Abort, and the actionable
            // text has to reach the status. It holds ONLY the verdict and a
            // bounded stderr tail — never the dumped bytes.
            let mut failure: Option<String> = None;
            let res = client
                .snapshot_create_stdin_outcome_with(
                    kopiur_kopia::StdinSnapshot {
                        source_path: &op.source_path,
                        stdin_file: &producer.file_name,
                        tags: &op.tags,
                        override_source: Some(&override_source),
                        opts: &op.create_options(),
                        // Bound kopia's FINALIZE phase (after stdin
                        // closes), which no existing timeout owned: the
                        // producer phase is already bounded inside
                        // `feed_from_pod` by `workloadExec.timeout`.
                        // Without this the mover Job could hang forever on
                        // a kopia wedged writing a manifest (#451).
                        finalize_timeout: Some(
                            std::time::Duration::from_secs(producer.timeout_seconds)
                                + kopiur_kopia::STDIN_FINALIZE_GRACE,
                        ),
                    },
                    async |stdin: &mut kopiur_kopia::StdinWriter<'_>| {
                        Ok(kopiur_mover::stream::feed_from_pod(
                            &kube_client,
                            producer,
                            stdin,
                            &mut failure,
                        )
                        .await)
                    },
                )
                .await;
            match res {
                Ok(o) => o,
                Err(e) => {
                    // A producer failure is the user's dump command, not
                    // kopia: report it as such so the status names the right
                    // thing to fix. kopia aborted before writing a manifest,
                    // so nothing partial survives either way.
                    return Err(match failure {
                        Some(detail) => MoverError::StreamExecFailed { detail },
                        None => kopia(KopiaOp::SnapshotCreate)(e),
                    });
                }
            }
        }
    };
    // Exhaustive: a deduped run and a real one are BOTH successes but are
    // not interchangeable, and the difference is invisible in the happy
    // path. Matching here is what stops a run that owns no manifest from
    // being reported as one that does (#351).
    let result = match outcome {
        kopiur_kopia::SnapshotCreateOutcome::Created(r) => *r,
        kopiur_kopia::SnapshotCreateOutcome::Unchanged => {
            // kopia declined to write a manifest: the source is
            // byte-identical to the previous snapshot. Nothing failed and
            // nothing new exists — the previous snapshot is still the live
            // restore point, and it belongs to the PREVIOUS Snapshot CR.
            // Report the outcome without a snapshot id, so this CR never
            // claims a manifest it does not own.
            info!(
                source = %op.source_path,
                identity = %override_source,
                "no files changed since the previous snapshot; no new snapshot written \
                 (files.ignoreIdenticalSnapshots)"
            );
            return Ok(StatusUpdate::unchanged_backup(
                started_at,
                chrono::Utc::now(),
            ));
        }
    };
    // kopia exits non-zero (→ a classified `PermissionDenied` failure above) when
    // unreadable files are FATAL. But under an `ignoreFileErrors`/`ignoreDirErrors`
    // policy it completes (exit 0) while still recording every skipped entry in
    // `rootEntry.summ.errors` — an otherwise-SILENT incomplete backup. Surface it:
    // the count rides on `status.stats.filesFailed` (set in `succeeded_backup`) and
    // the controller raises a warning condition + Event; log it here too.
    let skipped = result.entry_errors();
    if !skipped.is_empty() {
        warn!(
            skipped = skipped.len(),
            sample_path = %skipped[0].path,
            sample_error = %skipped[0].error,
            "backup completed but {} source entr{} unreadable and left out, so the \
             snapshot is incomplete. Fix: set mover.inheritSecurityContextFrom.pvcConsumer \
             or a matching runAsUser",
            skipped.len(),
            if skipped.len() == 1 { "y was" } else { "ies were" },
        );
    }
    Ok(StatusUpdate::succeeded_backup(&result, chrono::Utc::now()))
}
