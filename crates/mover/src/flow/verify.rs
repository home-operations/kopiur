//! The `Verify` flow (ADR-0005 §4): quick (`snapshot verify`) or deep
//! (scratch-restore) tier, the optional `successExpr`, and the status PATCH.

use kopiur_kopia::{ConnectSpec, KopiaClient, KopiaError};
use tracing::{error, info};

use kopiur_mover::error::{KopiaOp, MoverError, Result};
use kopiur_mover::resolve::matches_source;
use kopiur_mover::status::{patch_target_status, verify_failed_body, verify_ok_body};
use kopiur_mover::verify::quick_coverage;
use kopiur_mover::workspec::{self, MoverWorkSpec, RepositoryAccess, VerifyOp, VerifyTier};

use crate::flow::connect::connect_and_throttle;

/// Probe that the deep-verify scratch path is a writable mount: create the dir
/// tree (kopia's restore would otherwise `mkdir` it), then write and remove a
/// sentinel file. Surfaces a missing or read-only scratch volume as an explicit
/// [`MoverError::ScratchNotWritable`] before kopia turns it into an opaque
/// `mkdir … permission denied`. The probe file is cleaned up on success; on
/// failure the IO error carries the cause (NotFound / PermissionDenied / …).
fn probe_scratch_writable(path: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    let probe = std::path::Path::new(path).join(".kopiur-writable");
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// Drive a `Verify` run (ADR-0005 §4): connect, run the quick (`kopia snapshot
/// verify`) or deep (scratch-restore) tier, evaluate the optional CEL `successExpr`
/// over the result, and PATCH the `SnapshotPolicy` `.status.lastVerified` on
/// success. Owns its own connect lifecycle like maintenance. Returns an error
/// (non-zero exit → Job `Failed`) when a kopia call fails or `successExpr` rejects.
pub(crate) async fn run_verify_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &VerifyOp,
    connect: &ConnectSpec,
) -> Result<()> {
    info!(
        backend = spec.repository.kind_str(),
        tier = op.tier.kind_str(),
        policy = %spec.target_ref.name,
        "running verification"
    );
    // Connect AND cap, as one operation: verification READS the repository — a
    // deep verify scratch-restores a whole snapshot — so it is throttled like
    // any other data flow.
    if let Err(e) = connect_and_throttle(
        client,
        connect,
        spec.cache,
        &spec.throttle,
        RepositoryAccess::ReadWrite,
    )
    .await
    {
        return verify_terminal(spec, op, e.into_mover_error(KopiaOp::VerifyConnect)).await;
    }

    // Run the tier and collect the result environment for successExpr. A kopia
    // failure is terminal; a clean run yields the stats the predicate inspects.
    let (stats, restored, snapshot_id) = match &op.tier {
        VerifyTier::Quick(q) => {
            // Scope the verify to THIS policy's resolved identity. Without
            // `--sources`, `kopia snapshot verify` verifies every snapshot in
            // the repository, so on a shared ClusterRepository a per-policy
            // quick verify would re-verify every other identity's data and
            // `verifyFilesPercent` would sample the whole repository — issue
            // #250. The identity is the same `username@hostname:path` kopia
            // recorded the snapshot under.
            let mut opts = q.to_kopia();
            opts.sources = vec![spec.identity.source_spec()];
            if let Err(source) = client.snapshot_verify(&opts).await {
                let err = MoverError::Kopia {
                    op: KopiaOp::SnapshotVerify,
                    source,
                };
                return verify_terminal(spec, op, err).await;
            }
            // kopia `snapshot verify` reports no machine-readable file/byte counts on
            // its own, so derive the predicate environment from the snapshot manifest:
            // a healthy quick verify of a non-empty snapshot then satisfies the common
            // `stats.files > 0` predicate instead of always failing on a hardcoded 0.
            // `errors` is 0 — a passing verify found no integrity errors.
            //
            // The three arms are EXHAUSTIVE and mean three different things. The
            // `_ =>` catch-all they replace (#456) conflated "this identity has no
            // snapshot" with "the listing failed", and reported SUCCESS for both.
            match resolve_latest_snapshot(client, spec).await {
                Ok(Some(entry)) => {
                    let (stats, id) = quick_coverage(entry);
                    (stats, None, Some(id))
                }
                // TERMINAL, exactly as the deep arm below already treats it —
                // this is the #456 defect itself, not merely its trigger.
                // `kopia snapshot verify --sources <spec>` exits 0 when the
                // filter matches ZERO manifests, so falling through here
                // stamped `status.lastVerified` for a source path the
                // repository holds no snapshot for. A verification that covered
                // NOTHING is a failure, and the mover is the only place that
                // can know it: the controller's scheduling gate is an inference
                // about coverage from Snapshot CRs, which a strategy/override
                // change or an external deletion invalidates. Failing here
                // demotes that gate to an optimisation.
                Ok(None) => {
                    let err = MoverError::VerifyNoSnapshot {
                        source_path: spec.identity.source_path.clone(),
                    };
                    let msg = format!(
                        "quick verification found no snapshot for {}. Fix: run a backup \
                         first; if you changed sourcePathStrategy or sourcePathOverride, \
                         older snapshots are under the old path",
                        spec.identity.source_spec()
                    );
                    return verify_terminal_with(spec, op, err, &msg).await;
                }
                // A LISTING failure is a different verdict from "no snapshot":
                // the integrity verdict above may well be sound, but we cannot
                // PROVE what was covered, so we must not claim success.
                Err(source) => {
                    let err = MoverError::Kopia {
                        op: KopiaOp::SnapshotVerify,
                        source,
                    };
                    return verify_terminal(spec, op, err).await;
                }
            }
        }
        VerifyTier::Deep(d) => {
            // Resolve the snapshot id to restore: the controller's choice, else the
            // newest snapshot for this identity.
            let id = match &d.snapshot_id {
                Some(id) => id.clone(),
                None => match resolve_latest_snapshot(client, spec).await {
                    Ok(Some(entry)) => entry.id,
                    Ok(None) => {
                        let err = MoverError::VerifyNoSnapshot {
                            source_path: spec.identity.source_path.clone(),
                        };
                        return verify_terminal(spec, op, err).await;
                    }
                    Err(source) => {
                        let err = MoverError::Kopia {
                            op: KopiaOp::DeepVerifySnapshotList,
                            source,
                        };
                        return verify_terminal(spec, op, err).await;
                    }
                },
            };
            // Preflight: the scratch path must be a writable mount. Without it kopia's
            // restore dies with a cryptic `mkdir /scratch: permission denied` (the
            // non-root mover cannot create a dir under root-owned `/`). Probe first so
            // a missing/read-only scratch mount is a clear, classified, actionable
            // failure naming the fix, not an opaque kopia error.
            if let Err(source) = probe_scratch_writable(&d.scratch_path) {
                let err = MoverError::ScratchNotWritable {
                    path: std::path::PathBuf::from(&d.scratch_path),
                    uid: kopiur_api::common::MOVER_NONROOT_ID,
                    source,
                };
                return verify_terminal(spec, op, err).await;
            }
            if let Err(e) = client
                .snapshot_restore_with(
                    &id,
                    &d.scratch_path,
                    &kopiur_kopia::RestoreOptions {
                        parallel: d.parallel,
                        ..Default::default()
                    },
                )
                .await
            {
                let err = MoverError::Kopia {
                    op: KopiaOp::DeepVerifyRestore,
                    source: e,
                };
                return verify_terminal(spec, op, err).await;
            }
            // Count what the scratch-restore produced so `restored.files`/`stats.files`
            // are meaningful to a successExpr. A read failure here is non-fatal: we
            // treat the restore exit code as authoritative and report 0.
            let files = count_files(&d.scratch_path).unwrap_or(0);
            (
                kopiur_api::VerifyStats {
                    files,
                    bytes: 0,
                    errors: 0,
                },
                Some(kopiur_api::RestoredStats {
                    files,
                    checksum_matches: true,
                }),
                Some(id),
            )
        }
    };

    // Evaluate the optional CEL successExpr over the result — killing the silent
    // "0 files" success when the user opted in.
    if let Some(expr) = &op.success_expr {
        let mut snapshot = std::collections::BTreeMap::new();
        if let Some(id) = &snapshot_id {
            snapshot.insert("id".to_string(), id.clone());
        }
        let inputs = kopiur_api::SuccessExprInputs {
            stats,
            snapshot,
            restored,
            tier: op.tier.kind_str().to_string(),
            _marker: std::marker::PhantomData,
        };
        match kopiur_api::eval_success_expr(expr, &inputs) {
            Ok(true) => {}
            Ok(false) => {
                let err = MoverError::SuccessExprFalse { expr: expr.clone() };
                return verify_terminal(spec, op, err).await;
            }
            Err(e) => {
                let err = MoverError::SuccessExprEval { source: e };
                return verify_terminal(spec, op, err).await;
            }
        }
    }

    patch_target_status(
        &spec.target_ref,
        &verify_ok_body(
            op.tier.kind_str(),
            verify_stamp_key(op),
            &chrono::Utc::now(),
        ),
    )
    .await;
    info!(tier = op.tier.kind_str(), "verification succeeded");
    Ok(())
}

/// The newest snapshot for this run's identity: source path AND
/// username/hostname must all match, not path alone — the same path repeats
/// across namespaces (and, in a shared repository, across clusters), so a
/// path-only pick could quick/deep-verify or restore-heal a DIFFERENT
/// source's data. Reuses [`kopiur_mover::resolve::matches_source`], the same
/// identity-aware predicate the delete/pin self-heal matchers use. The full
/// manifest entry is returned so callers can read both its id (deep-verify
/// restore target) and its `stats` (quick-verify predicate environment).
async fn resolve_latest_snapshot(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
) -> Result<Option<kopiur_kopia::SnapshotListEntry>, KopiaError> {
    let mut list = client.snapshot_list(None).await?;
    list.sort_by_key(|e| std::cmp::Reverse(e.end_time));
    let identity = &spec.identity;
    Ok(list.into_iter().find(|e| {
        matches_source(
            e,
            &identity.source_path,
            Some((&identity.username, &identity.hostname)),
        )
    }))
}

/// Best-effort recursive file count under `dir` for the deep-verify result
/// environment. Returns `None` on any IO error (the caller treats it as 0).
fn count_files(dir: &str) -> Option<i64> {
    fn walk(dir: &std::path::Path, count: &mut i64) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if ft.is_dir() {
                walk(&entry.path(), count)?;
            } else if ft.is_file() {
                *count += 1;
            }
        }
        Ok(())
    }
    let mut count = 0i64;
    walk(std::path::Path::new(dir), &mut count).ok()?;
    Some(count)
}

/// The (repository x member) `verificationStamps` key this verify run owns, or
/// `None` for the classic flat flow (one repository, one verification member).
///
/// `repository_key` is the pre-#456 fallback, so a Job already in flight across
/// the upgrade (its work spec rides its own env) still stamps the per-repository
/// entry it was minted for. It is ALSO the discriminator for who may write the
/// `status.conditions` array — see [`verify_failed_body`].
fn verify_stamp_key(op: &VerifyOp) -> Option<&str> {
    op.stamp_key.as_deref().or(op.repository_key.as_deref())
}

/// A terminal verify failure: report `err`'s own `Display` (which names the
/// failing op) on the `SnapshotPolicy`, log it at error level with its class
/// (so `grep class=` finds every verify failure), and return it so the Job
/// fails.
async fn verify_terminal(spec: &MoverWorkSpec, op: &VerifyOp, err: MoverError) -> Result<()> {
    let message = err.to_string();
    verify_terminal_with(spec, op, err, &message).await
}

/// [`verify_terminal`] with a more specific condition `message` than `err`'s
/// `Display` (e.g. a fix naming the policy knob that moved the source path).
async fn verify_terminal_with(
    spec: &MoverWorkSpec,
    op: &VerifyOp,
    err: MoverError,
    message: &str,
) -> Result<()> {
    let stamp_key = verify_stamp_key(op);
    report_verify_terminal(
        &patch_target_status,
        &spec.target_ref,
        stamp_key,
        err,
        message,
    )
    .await
}

/// The body of [`verify_terminal_with`], over an injected status `patch` (the
/// unit tests' seam; production passes [`patch_target_status`]).
///
/// Reported from the one run that owns the conditions array: a cell of #456's
/// (repository x member) fan-out writes NOTHING here, because N of them run
/// concurrently on one policy and a merge-patched `conditions` array replaces
/// its siblings' — and the controller's `Ready`. See [`verify_failed_body`] for
/// what surfaces the failure instead. The error-level log is unconditional.
pub(crate) async fn report_verify_terminal(
    patch: &impl AsyncFn(&workspec::TargetRef, &serde_json::Value),
    target: &workspec::TargetRef,
    stamp_key: Option<&str>,
    err: MoverError,
    message: &str,
) -> Result<()> {
    if let Some(body) = verify_failed_body(stamp_key, message) {
        patch(target, &body).await;
    }
    error!(class = %err.kopia_class(), "{message}");
    Err(err)
}
