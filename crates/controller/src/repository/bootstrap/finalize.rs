//! Reflect a finished bootstrap Job's SUCCESS into the repository status, once
//! for both kinds; failures route to [`super::failure`].

use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::ResourceExt;
use kube::runtime::controller::Action;

use kopiur_api::RepositoryPhase;
use kopiur_api::backend::Backend;
use kopiur_api::common::CatalogBounds;
use kopiur_api::repository::resolve_index_blob_warn_threshold;
use kopiur_mover::bootstrap::BootstrapResult;

use super::BootstrapScope;
use super::failure::finalize_bootstrap_failure;
use crate::catalog;
use crate::error::Result;
use crate::health;
use crate::io;
use crate::repository::catalog_scan::run_catalog_scan;
use crate::repository::shared::RepoObject;
use crate::repository::status;

/// Reflect a finished bootstrap Job into the repository status (either kind). On success:
/// `Ready` + uniqueId, then materialize discovered Snapshots from the returned
/// snapshots. On failure: `Failed` + an actionable `Bootstrapped=False`
/// condition carrying the kopia error class/message.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_bootstrap<R: RepoObject>(
    s: BootstrapScope<'_, R>,
    job_name: &str,
    // The Job's terminal state, WHY included (issue #414): a deadline kill is
    // classified apart from a crashed/never-scheduled mover.
    job_terminal: io::MoverJobTerminal,
    // The `activeDeadlineSeconds` the Job actually ran with, for the
    // deadline-kill condition message.
    job_deadline_secs: i64,
    // True when this is a health-probe re-run of an already-`Ready` repo (same
    // spec): the result is interpreted as a probe (the `BackendReachable`
    // condition carries the outcome; the phase follows `health::breaker_verdict`
    // — `Ready` under Alert/below-threshold, `Degraded` once the breaker opens)
    // and the Job is consumed exactly once (deleted after processing).
    probe_run: bool,
    // #380: whether the launch that produced this result armed a `spec.seed`.
    // Drives the mover-skew guard (a seed-armed success MUST carry a seed
    // outcome) and the `Seeded` condition fold. A Job launched before the seed
    // was added cannot reach here mis-labelled: adding `spec.seed` bumps
    // `metadata.generation`, and `stale_bootstrap_job` recycles a terminal Job
    // stamped with an older one before its result is ever read.
    seed_armed: bool,
    // When the Job that produced this result FINISHED — the instant its
    // index-blob count was actually observed. Stable across the re-runs this
    // arm makes while the finished Job lingers, which is what keeps a stale
    // observation from outranking a fresher post-maintenance recount (#458).
    index_blob_observed_at: &str,
    // The password Secret revision stamped on the Job at launch
    // (`io::bootstrap_job_credential_version`); recorded on success only (#798).
    job_cred_version: Option<&str>,
) -> Result<Action> {
    let BootstrapScope {
        ctx,
        repo,
        name,
        job_ns,
        api,
        backend,
    } = s;
    let result = status::read_bootstrap_result(ctx, job_ns, job_name).await?;

    // Classify the (result, job state) pair as a typed outcome (ADR §5.5): a
    // result-less failed Job and a kopia-rejected connect are distinct,
    // exhaustively-handled modes — never a silent `Failed/Unknown` with no
    // Event — and the success arm *owns* the result, so there is no
    // `.expect()` invariant to get wrong.
    let result = match io::bootstrap_outcome(
        result,
        job_terminal,
        job_name,
        seed_armed,
        job_deadline_secs,
    ) {
        // Result not visible yet (write/propagation race): requeue briefly rather
        // than guessing. A truly result-less Job stays terminal for the next pass.
        io::BootstrapOutcome::ResultPending => {
            tracing::warn!(repo = %name, "bootstrap Job complete but result not readable yet; requeueing");
            return Ok(Action::requeue(Duration::from_secs(5)));
        }
        io::BootstrapOutcome::Failed(failure) => {
            return finalize_bootstrap_failure(s, job_name, failure, probe_run, seed_armed).await;
        }
        io::BootstrapOutcome::Succeeded(result) => result,
    };

    // The apply is best-effort (see the mover), so a failure leaves the repository Ready
    // with `status.parameters.epoch` silently disagreeing with `spec`. Say so out loud —
    // the whole point of #258 is that a user set a value expecting it to take effect.
    if let Some(err) = &result.epoch_error {
        tracing::warn!(error = %err, repo = %repo.name_any(), "epoch/blob-retention parameters were not applied");
        io::publish_warning_event(
            ctx,
            repo,
            health::EPOCH_PARAMETERS_NOT_APPLIED_REASON,
            health::FIX_EPOCH_PARAMETERS_ACTION,
            &io::epoch_parameters_not_applied_note(err),
        )
        .await;
    }
    let now = chrono::Utc::now().to_rfc3339();
    let SuccessPatch {
        mut status_patch,
        conditions,
        index_blob_event,
    } = success_patch(
        repo,
        backend,
        name,
        &result,
        job_cred_version,
        index_blob_observed_at,
        probe_run,
        &now,
    );
    // Non-blocking MassDeletionHeld condition from the live Snapshot store
    // (mirrors IndexBlobHealth), folded into the same conditions array before the
    // kstatus set_ready so the merge-patch replace carries it too.
    let conditions = status::fold_mass_deletion(ctx, repo, &conditions).await;
    // #380: fold the seed outcome into the SAME conditions array and status
    // patch. `bootstrap_outcome` has already refused a seed-armed success that
    // carries no outcome (the mover-skew guard), so `result.seed` being present
    // here is proof the running mover understood the request.
    let seed_fold = result
        .seed
        .as_ref()
        .map(|outcome| crate::repo_seed::seed_success_fold(outcome, repo.any().seed(), &now));
    let conditions = match seed_fold.as_ref() {
        Some(fold) => io::upsert_condition(
            &conditions,
            kopiur_api::consts::SEEDED_CONDITION,
            true,
            fold.reason,
            &fold.message,
            repo.meta().generation,
        ),
        // No seed outcome on a SUCCESSFUL bootstrap means this repository has
        // no `spec.seed` any more (a standing one always produces an outcome,
        // and the skew guard already refused a seed-armed success without one).
        // Any `Seeded=False` left over from a park, or from an in-flight seed
        // the user has since removed, is now a claim about nothing — drop it,
        // or the repository goes Ready carrying a permanent phantom block.
        None => crate::repo_seed::drop_seed_condition(&conditions),
    };
    if let Some(fold) = seed_fold.as_ref() {
        crate::repo_seed::merge_seed_status(&mut status_patch, &fold.status);
    }
    // Publish the standard kstatus Ready/Reconciling/Stalled conditions for the
    // healthy repository (issue #245), layered onto the conditions built above so
    // the merge-patch replace of `conditions` still carries Bootstrapped and
    // IndexBlobHealth. A resume reaches this path and MUST overwrite the stale
    // `Suspended`-reasoned entries left by the suspend branch, else Flux
    // `wait: true` hangs on a repository that is actually Ready.
    let conditions = io::set_ready(
        &conditions,
        repo.meta().generation,
        io::ready_outcome_for_phase(&RepositoryPhase::Ready),
        "Bootstrapped",
        if result.created {
            "created a new repository"
        } else {
            "connected to the existing repository"
        },
    );
    status_patch["conditions"] = serde_json::to_value(&conditions).unwrap_or_default();
    // Guarded write: this path re-runs on EVERY reconcile while the finished
    // bootstrap Job exists, so the steady-state pass must be a true no-op — a
    // re-write of identical status would bump `resourceVersion` and re-trigger
    // this reconciler through its own primary watch, in a tight loop.
    let current = repo.status_json();
    let wrote = io::patch_status_if_changed(api, name, current.as_ref(), status_patch).await?;
    // #380: the seed metric and Event fire on the TRANSITION only. This arm
    // re-runs on every reconcile while the finished bootstrap Job lingers (~1h
    // TTL), so gating on `wrote` is what keeps one seed from minting one
    // counter increment per requeue.
    if let Some(fold) = seed_fold.as_ref()
        && wrote
    {
        ctx.metrics.inc_repository_seed(
            R::KIND_STR,
            repo.metric_ns(),
            name,
            crate::repo_seed::seed_mode_of(
                result.seed.as_ref().expect("seed_fold implies result.seed"),
            ),
            fold.outcome,
        );
        if let Some(note) = fold.event.as_deref() {
            io::publish_normal_event(
                ctx,
                repo,
                crate::consts::REPOSITORY_SEEDED_REASON,
                crate::consts::REVIEW_SEEDED_HISTORY_ACTION,
                note,
            )
            .await;
        }
        // The projected copies of a migrate seed's SOURCE credentials can no
        // longer be read by anything: the seeding Job is finished and no later
        // bootstrap arms a seed (`status.uniqueId` is pinned by this very
        // patch). Best-effort; never fails a bootstrap that succeeded.
        crate::repo_seed::reap_seed_projection(
            ctx,
            job_ns,
            name,
            &io::owner_ref_for(repo, R::KIND_STR)?.uid,
        )
        .await;
    }
    // Fire the Warning Event only on the transition into unhealthy (not on every
    // requeue while it stays unhealthy). Non-blocking: the repo is still Ready.
    if let Some(w) = index_blob_event {
        io::publish_warning_event(ctx, repo, w.reason, w.action, &w.message).await;
    }

    // Materialize/expire discovered Snapshots from the snapshots the Job
    // returned — once per result: after the first scan stamps `lastRefreshAt`,
    // re-reads of the same finished Job skip the (stale) listing, and the next
    // due refresh recycles the Job for a fresh one. `scan_due`'s generation arm
    // covers the spec-change recycle: that fresh result must be scanned NOW
    // (e.g. a tightened `catalog.retain` expires rows), not at the next timed
    // refresh — `repo` is the pre-reconcile cache, so its observedGeneration is
    // still the old one exactly once per spec change.
    let interval = CatalogBounds::effective_refresh_interval(repo.spec_catalog());
    // `snapshot_count: None` = the listing DID NOT RUN (a probe-only result,
    // #414) — running the scan over it would expire every discovered Snapshot
    // and zero the stats against an empty list. Skipping leaves any pending
    // scan-request token un-honored, so `bootstrap_recycle_due`'s token arm
    // recycles the Job for a full run — the launch-side `probe_only` gating
    // makes this arm unreachable in practice; this is its belt.
    let scan_outcome = if let Some(snapshot_count) = result.snapshot_count
        && catalog::scan_due(
            repo.meta().generation,
            repo.any().observed_generation(),
            repo.last_refresh_at(),
            interval,
            CatalogBounds::periodic_refresh_enabled(repo.spec_catalog()),
            repo.scan_requested_token(),
            repo.scan_requested_honored(),
            chrono::Utc::now(),
        ) {
        run_catalog_scan(
            ctx,
            repo,
            name,
            &result.snapshots,
            snapshot_count,
            &catalog::coverage_for(&result),
            result.foreign_suffix_dropped,
            result.logical_bytes,
        )
        .await
    } else {
        Ok(())
    };

    // Ensure the managed Maintenance for this repo (ADR §3.7). Build on the
    // conditions we just patched (which include `Bootstrapped`), NOT the stale
    // cached object — otherwise this patch would drop the `Bootstrapped`
    // condition we set above (both writes replace the whole conditions array).
    // §11: a ReadOnly repository runs no maintenance — skip the projection.
    status::ensure_repo_maintenance(ctx, repo, name, api, &conditions).await;

    // A failed scan (e.g. `CatalogExpiryIncomplete` while reclaiming a large
    // post-#476 backlog) must not also block the maintenance projection above:
    // surface it only now. It still returns before a probe Job is deleted, so
    // the unconsumed result stays readable for the retry.
    scan_outcome?;

    // A probe consumes its Job exactly once: delete it so the steady state has no
    // lingering finished Job to re-read (no churn) and the next probe is a fresh
    // connect. Requeue on the probe cadence (or the catalog cadence, whichever is
    // sooner) so the next probe fires on time even when `periodicRefresh` is off.
    if probe_run {
        status::delete_bootstrap_job(ctx, job_ns, job_name).await?;
    }
    Ok(Action::requeue(status::probe_aware_reconcile_interval(
        repo,
    )))
}

/// The success arm's status body before the asynchronous folds
/// (mass-deletion, seed, kstatus Ready). Pure.
pub(crate) struct SuccessPatch {
    /// `phase: Ready`, `uniqueId`, `observedGeneration`, the credential and
    /// parameter mirrors, index-blob `storageStats`, the probe-success health,
    /// and the kind's [`RepoObject::extra_status`].
    pub status_patch: serde_json::Value,
    /// `Bootstrapped=True`, `IndexBlobHealth`, `BackendReachable` folded onto the
    /// existing conditions.
    pub conditions: Vec<Condition>,
    /// The too-many-index-blobs Warning, on the transition into unhealthy only.
    pub index_blob_event: Option<health::IndexBlobWarning>,
}

/// Build the [`SuccessPatch`] for a successful bootstrap `result`. Pure.
///
/// `storageStats` carries ONLY the index-blob observation: for BOTH kinds,
/// `storageStats.snapshotCount` is written by the catalog scan alone
/// ([`crate::repository::catalog_scan::run_catalog_scan`], when
/// `catalog::scan_due`), never stamped from `result.snapshot_count` here
/// (arbiter verdict CTL-C-1) — so it is always paired with the
/// `totalSizeBytes` of the same observation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn success_patch<R: RepoObject>(
    repo: &R,
    backend: &Backend,
    name: &str,
    result: &BootstrapResult,
    job_cred_version: Option<&str>,
    index_blob_observed_at: &str,
    probe_run: bool,
    now: &str,
) -> SuccessPatch {
    // Success: Ready + uniqueId + a Bootstrapped=True condition.
    let mut conditions = status::bootstrap_condition(
        repo,
        true,
        "Bootstrapped",
        if result.created {
            "created a new repository"
        } else {
            "connected to the existing repository"
        },
    );
    // Index-blob health (ADR-0005 §13): fold the IndexBlobHealth condition into the
    // SAME conditions array (a status patch replaces the whole array), and stamp
    // the observed count on storageStats. `index_blob_count` is best-effort in the
    // mover — `None` means the count couldn't be read this run, so leave the prior
    // condition/count untouched. The Warning event fires only on the transition.
    let threshold = resolve_index_blob_warn_threshold(repo.spec_health());
    let mut index_blob_event = None;
    let mut status_patch = serde_json::json!({
        "phase": "Ready",
        "backend": backend.kind_str(),
        "uniqueId": result.unique_id,
        // Track the generation this result was taken for — the recycle gate
        // compares it so a spec edit re-runs the bootstrap instead of
        // re-reporting the old repository's identity forever.
        "observedGeneration": repo.meta().generation,
    });
    // Kind-only fields (`ClusterRepository.status.allowedNamespaceCount`).
    for (key, value) in repo.extra_status() {
        status_patch[key] = value;
    }
    // The Job connected, so record the password Secret revision it was launched
    // with (#798). Success only: a failed mover connect records nothing, and a
    // Job from before the stamp existed leaves it to the steady-state backfill.
    if let Some(version) = job_cred_version {
        status_patch["resolvedCredentialVersion"] = serde_json::Value::String(version.to_string());
    }
    // Mirror the parameters the repository actually reports (#258 epoch, #332 blob
    // retention). The apply is best-effort in the mover, so this is what keeps it honest: a
    // `spec.parameters` that failed to land stays visible here as drift from spec, rather
    // than as silence.
    //
    // Built as ONE map and assigned once. `status_patch` is a local Value assembled
    // key-by-key before a single patch, so two `status_patch["parameters"] = json!(..)`
    // statements would not merge — the second would drop the first outright, silently.
    {
        let mut params = serde_json::Map::new();
        if let Some(epoch) = &result.epoch {
            params.insert("epoch".into(), serde_json::json!(epoch));
        }
        if let Some(retention) = &result.blob_retention {
            params.insert("blobRetention".into(), serde_json::json!(retention));
        }
        if !params.is_empty() {
            status_patch["parameters"] = serde_json::Value::Object(params);
        }
    }
    if let Some(count) = result.index_blob_count {
        let upd = health::reconcile_index_blob_health(
            &conditions,
            count,
            threshold,
            repo.meta().generation,
        );
        conditions = upd.conditions;
        index_blob_event = upd.event;
        // Merge-patch: setting storageStats.indexBlobCount preserves snapshotCount.
        // `indexBlobCountAt` (#458) records WHEN the count was observed, so the
        // steady-state pass can tell whether a maintenance recount superseded
        // it. It is the Job's completion time, NOT `now`: this arm re-runs on
        // every reconcile while the finished Job lingers, and re-stamping the
        // same Job's observation as "just now" would let a stale count outrank
        // a genuinely fresher recount taken after compaction.
        let prior = health::prior_index_blob_observation(repo.any().storage_stats());
        status_patch["storageStats"] = serde_json::json!({
            "indexBlobCount": count,
            "indexBlobCountAt": health::index_blob_count_stamp(
                prior.map(|(c, _)| c),
                prior.and_then(|(_, at)| at),
                count,
                index_blob_observed_at,
            ),
        });
    }
    // Unified success fold (#345): ANY successful finalize — probe or strict —
    // is a fresh backend verdict, so fold probe-success health (stamp
    // `lastProbeAt`/`lastHealthyAt`, clear the failure debounce, set
    // `BackendReachable=True`) into the patch. CONDITIONALLY: this arm re-runs
    // on every reconcile while the finished strict Job lingers (~1h TTL) and
    // the guarded write below depends on the steady-state pass being a
    // byte-stable no-op, so `health::success_fold` refuses when nothing would
    // change (seeded, healthy, not a probe). The seed case stops
    // `health_probe_due` (which fires on `lastProbeAt == None`) from launching
    // a redundant probe Job fleet-wide right after the default-on upgrade; the
    // heal case is what closes the breaker after a re-connect succeeds.
    let existing_conditions = repo.any().conditions();
    if let Some(fold) = health::success_fold(
        probe_run,
        repo.any().health(),
        health::backend_reachable_true(existing_conditions),
        now,
    ) {
        let upd = health::reconcile_probe_success(&conditions, now, repo.meta().generation);
        conditions = upd.conditions;
        // Explicit-null patch so the merge clears the failure counters (a `None`
        // would be elided and leave the prior streak, re-firing on the next failure).
        status_patch["health"] = fold.health_patch;
    }
    // Part A invariant: a probe NEVER rebinds identity. Keep the pinned
    // `uniqueId` so a backend re-initialized at the old location by another party
    // (same password) can't silently overwrite `status.uniqueId` on connect.
    if probe_run && let Some(pinned) = repo.status_unique_id() {
        if result.unique_id.as_deref() != Some(pinned) {
            tracing::warn!(
                repo = %name, pinned, observed = ?result.unique_id,
                "health probe found a different repository at the backend; keeping the recorded uniqueId"
            );
        }
        status_patch["uniqueId"] = serde_json::Value::String(pinned.to_string());
    }
    SuccessPatch {
        status_patch,
        conditions,
        index_blob_event,
    }
}
