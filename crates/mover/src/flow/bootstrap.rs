//! The `BootstrapRepository` flow: connect-first (adopt), create or seed only
//! when the pure init decision says so, then read identity, parameters and the
//! catalog into a [`BootstrapResult`] persisted for the controller.

pub(crate) mod init;
pub(crate) mod result;
pub(crate) mod seed;

use kopiur_kopia::{ConnectSpec, KopiaClient, KopiaError, KopiaErrorClass};
use tracing::{error, info, warn};

use kopiur_mover::bootstrap::{BootstrapInitAction, BootstrapResult, SeedOutcome};
use kopiur_mover::error::{MoverError, Result};
use kopiur_mover::workspec::{BootstrapRepositoryOp, MoverWorkSpec, maintenance_restamp_target};

use crate::flow::bootstrap::init::{
    bootstrap_connect_probe, bootstrap_create_arm, bootstrap_declined, bootstrap_seed_arm,
};
use crate::flow::bootstrap::result::{
    digest_salt, log_catalog_preparation, write_bootstrap_result,
};

/// Drive a `BootstrapRepository` run: connect/create, write the result to the
/// work-spec ConfigMap (so the controller can read it even on failure), and
/// translate success/failure into the process exit code.
pub(crate) async fn run_bootstrap_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    connect: &ConnectSpec,
    result_configmap: Option<&str>,
    kopia_binary: Option<&str>,
) -> Result<()> {
    info!(
        backend = spec.repository.kind_str(),
        auto_create = op.auto_create,
        repository = %spec.target_ref.name,
        "bootstrapping repository"
    );
    let result = run_bootstrap(client, spec, op, connect, kopia_binary).await;
    // Persist BEFORE returning: a failed bootstrap still exits non-zero (so the
    // Job is marked Failed and backoff is bounded), but the controller must be
    // able to read the structured failure to set an actionable Repository status.
    write_bootstrap_result(spec, &result, result_configmap).await;
    if result.success {
        info!(
            backend = spec.repository.kind_str(),
            created = result.created,
            unique_id = ?result.unique_id,
            snapshot_count = result.snapshot_count,
            "repository bootstrap succeeded"
        );
        Ok(())
    } else {
        // Surface the full failure on stdout (class + human message + the kopia
        // stderr tail) so `kubectl logs` on the bootstrap Job tells the whole
        // story without needing the result ConfigMap.
        let (class, message, stderr_tail) = result
            .failure
            .as_ref()
            .map(|f| {
                (
                    f.kopia_error_class.as_str(),
                    f.message.as_str(),
                    f.stderr_tail.as_deref().unwrap_or(""),
                )
            })
            .unwrap_or(("Unknown", "repository bootstrap failed", ""));
        error!(
            backend = spec.repository.kind_str(),
            class, stderr_tail, "repository bootstrap failed terminally: {message}"
        );
        Err(MoverError::BootstrapFailed {
            class: KopiaErrorClass::from_label(class),
            message: message.to_string(),
        })
    }
}

/// The bootstrap routine: connect-first (adopt an existing repo), create only
/// when gated by [`should_attempt_create`], then read identity + catalog.
async fn run_bootstrap(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    connect: &ConnectSpec,
    kopia_binary: Option<&str>,
) -> BootstrapResult {
    let connect_spec = connect.clone();

    // Bootstrap (repo adopt/create) is a controller-driven probe, not a data run, so
    // it connects with kopia's default cache budgets.
    let cache = kopiur_kopia::CacheTuning::default();
    let mut created = false;
    // `seeded` is blob-mode seeding's counterpart to `created`: the repository
    // was initialized (or finished) by this run, but by COPYING another
    // cluster's storage rather than by `repository create`. It stays out of
    // `created` on purpose (the controller's created-vs-connected event, and the
    // create-time-only maintenance stamp, both key on a genuine create) and
    // instead drives the unconditional owner restamp below — the copied
    // `kopia.maintenance` blob names the source cluster's operator, which under
    // `OwnFormatsOnly` the normal self-heal would refuse to touch, yielding
    // maintenance forever.
    let mut seeded = false;

    // A throttle the connection could not accept ends the bootstrap here — the
    // probe learned nothing about the backend, so there is no verdict to carry on
    // with.
    let probe =
        match bootstrap_connect_probe(client, &connect_spec, cache, op, &spec.throttle).await {
            Ok(p) => p,
            Err(result) => return *result,
        };
    let (connect_err, local_initialized, uninitialized) =
        (probe.err, probe.local_initialized, probe.uninitialized);
    // A successful connect over a NON-resuming armed seed is the documented
    // standing no-op, and its outcome must be emitted even though nothing ran:
    // the controller reads its presence as proof this mover image understood
    // `spec.seed` at all. Computed up front so the invariant holds on every
    // route out of the match below; the Seed arm overwrites it with what the
    // seed actually did.
    let mut seed_outcome: Option<SeedOutcome> = probe.already_initialized;

    // ONE decision, exhaustive over its outcomes (issue #380): what this connect
    // is answered with. Proceed / Fail / Create / Seed.
    match probe.action {
        // Connected and usable — the ordinary connect-to-existing path.
        BootstrapInitAction::Proceed => {}
        BootstrapInitAction::Fail => {
            // `Fail` is only ever returned for a FAILED connect, so the error is
            // present. Expressed as a match rather than an unwrap so a future
            // rearrangement degrades to carrying on with a repository that IS
            // connected, instead of panicking mid-disaster-recovery.
            if let Some(e) = connect_err.as_ref() {
                return bootstrap_declined(op, &spec.target_ref, e, uninitialized);
            }
        }
        BootstrapInitAction::Create => {
            info!(
                class = ?connect_err.as_ref().map(KopiaError::class),
                "connect failed; attempting repository create"
            );
            if let Err(result) =
                bootstrap_create_arm(client, op, &connect_spec, cache, &spec.throttle).await
            {
                return *result;
            }
            created = true;
        }
        BootstrapInitAction::Seed => {
            // Unreachable without a seed (`Seed` is only ever returned when one
            // is armed), but expressed as a `let else` rather than an `unwrap`
            // so a future rearrangement degrades to a real failure instead of a
            // panic in the middle of a disaster recovery.
            //
            // TERMINAL, and deliberately not one of the seed classes: this would
            // be the mover disagreeing with itself, which no retry can resolve.
            // Classifying it retryable would spin a Job every two minutes
            // forever while hiding the defect behind it.
            let Some(seed) = op.seed.as_ref() else {
                return BootstrapResult::internal_inconsistency(
                    "bootstrap_init_action selected Seed for a work spec that carries no spec.seed payload",
                );
            };
            match bootstrap_seed_arm(
                client,
                spec,
                op,
                seed,
                &connect_spec,
                cache,
                kopia_binary,
                local_initialized,
            )
            .await
            {
                Ok((was_created, outcome)) => {
                    created = was_created;
                    seeded = !was_created;
                    seed_outcome = Some(outcome);
                }
                Err(result) => return *result,
            }
        }
    }

    // Self-heal a stale maintenance owner on connect-to-EXISTING. The stable,
    // lease-derived owner is only stamped on CREATE (above); a repo created by an
    // older operator (or where that stamp failed) keeps kopia's auto-assigned
    // EPHEMERAL pod identity as the owner, so every later maintenance mover sees a
    // foreign owner and — with the default `takeoverPolicy: Never` — yields forever:
    // full maintenance never runs and index blobs accumulate ("too many index
    // blobs"). `maintenance set --owner` is NOT owner-gated (only `run` is), so we
    // re-stamp the stable owner here, making maintenance match without a manual
    // `takeoverPolicy: Force`. Best-effort — a failed read/stamp degrades to the
    // pre-existing Force-recovery path rather than failing the bootstrap.
    if !created && let Some(desired) = op.maintenance_owner.as_deref() {
        match client.maintenance_info().await {
            Ok(info) => {
                if let Some(owner) = maintenance_restamp_target(
                    created,
                    seeded,
                    Some(desired),
                    op.restamp_policy,
                    &op.maintenance_owner_aliases,
                    &info.owner,
                ) {
                    match client.maintenance_set_owner(owner).await {
                        Ok(()) => info!(
                            %owner,
                            stale = %info.owner,
                            "re-stamped stale maintenance owner on existing repository"
                        ),
                        Err(e) => warn!(
                            %owner,
                            class = %e.class(),
                            "could not re-stamp stale maintenance owner; maintenance may need takeoverPolicy=Force once"
                        ),
                    }
                }
            }
            Err(e) => warn!(
                class = %e.class(),
                "could not read maintenance owner to self-heal; continuing bootstrap"
            ),
        }
    }

    // One status read serves both the unique id and the epoch-parameter reconcile below —
    // it already sits after the create/connect and after the maintenance-owner block, which
    // is exactly where the mutable parameters can be applied.
    let mut status = match client.repository_status().await {
        Ok(s) => s,
        Err(e) => return BootstrapResult::failed(&e),
    };
    let unique_id = Some(status.unique_id_hex.clone());

    let mut epoch_error: Option<String> = None;
    // Reconcile mutable repository parameters (#258). Applies on the connect-to-existing
    // branch as much as on a create — that is the point: `spec.parameters.epoch` is a
    // declaration about a LIVE repository, and the generation-bump re-bootstrap is what
    // delivers an edit to it.
    //
    // Best-effort, exactly like the maintenance-owner stamp above: a bad parameter must not
    // fail the bootstrap and take an otherwise-healthy repository to `Failed`. The apply
    // stays visible either way — `status.parameters.epoch` mirrors what the repository
    // actually reports, so a failed apply shows up as drift from `spec` rather than as
    // silence.
    //
    // Only on drift. `set-parameters` rewrites the format blob and invalidates every other
    // kopia client's cached copy of it ("you must disconnect and re-connect all other Kopia
    // clients"), so an unconditional apply would churn the whole fleet on every bootstrap.
    if op.read_only {
        // Defense in depth: admission rejects `mode: ReadOnly` + `spec.parameters`, and the
        // controller does not send them — but `set-parameters` HARD-ERRORS on a read-only
        // connection (`storage is read-only`), so never risk it.
        if !op.epoch_parameters.is_empty() || op.blob_retention.is_some() {
            warn!("skipping repository set-parameters: this repository is connected read-only");
        }
    } else if let Some(args) = kopiur_mover::workspec::parameters_drift(
        &op.epoch_parameters,
        status.content_format.epoch_parameters.as_ref(),
        op.blob_retention.as_ref(),
        status.blob_retention.as_ref(),
    ) {
        match client.repository_set_parameters(&args).await {
            Ok(()) => {
                info!(
                    flags = ?args.args(),
                    "applied kopia repository set-parameters (spec.parameters drifted)"
                );
                // Re-read so the mirror reports what LANDED, not the pre-apply observation
                // — otherwise status would show drift immediately after converging. Only
                // on the drift path, so the steady state still costs one status call.
                match client.repository_status().await {
                    Ok(s) => status = s,
                    Err(e) => warn!(
                        class = %e.class(),
                        "set-parameters applied but re-reading status failed; \
                         status.parameters will lag until the next bootstrap"
                    ),
                }
            }
            Err(e) => {
                // Best-effort, like the maintenance-owner restamp above: a bad parameter
                // must not take an otherwise healthy repository to `Failed`. But it must
                // not be silent either — carry the reason back so the controller can raise
                // a Warning event, rather than leaving only this log line and a
                // status.parameters that quietly disagrees with spec.
                warn!(
                    class = %e.class(),
                    "could not apply repository set-parameters; continuing bootstrap"
                );
                // ONE error channel, because it is one command: epoch tuning and blob
                // retention ride the same `set-parameters` invocation, so they succeed or
                // fail together and splitting the reason would invent a distinction kopia
                // does not make. The message names both so the reader knows what to check.
                epoch_error = Some(format!(
                    "kopia repository set-parameters failed ({}): {}. spec.parameters was not \
                     applied; status.parameters shows the live values. Fix: correct \
                     spec.parameters (for blobRetention, the bucket must support object \
                     lock)",
                    e.class(),
                    e
                ));
            }
        }
    }
    let observed_epoch = status
        .content_format
        .epoch_parameters
        .as_ref()
        .map(kopiur_mover::workspec::observed_epoch);
    // Note the different nesting: epoch parameters live under `contentFormat`, blob
    // retention is a TOP-LEVEL key of `repository status --json`.
    let observed_blob_retention = status
        .blob_retention
        .as_ref()
        .map(kopiur_mover::workspec::observed_blob_retention);

    // List to report an authoritative snapshot count (unaffected by either
    // the foreign-suffix prefilter or the cap below); return the entries for
    // materialization only when scanning is requested. A `probe_only` run
    // (#414) skips the listing entirely — it is the O(snapshots) step that
    // makes probe cost scale with catalog size — and reports `None` so the
    // controller leaves the prior catalog/stats untouched. A seed-armed run
    // never skips (the seed verdict below needs repository contents, and a
    // probe is only ever armed for an already-bootstrapped repository).
    //
    // `snapshot list --all`, not the source-less plain list (issue #476): this
    // listing is load-bearing twice over — the seed backstop below makes a
    // repository-stranding decision on its length, and the catalog's membership
    // digest makes row-EXPIRING decisions on its contents. Plain `snapshot
    // list` happens to be unscoped on kopia 0.23.1, but only `--all` promises
    // it (see `KopiaClient::snapshot_list_all`). Complete snapshots only.
    let listing = if op.probe_only && op.seed.is_none() {
        None
    } else {
        match client.snapshot_list_all().await {
            Ok(l) => Some(l),
            Err(e) => return BootstrapResult::failed(&e),
        }
    };
    let snapshot_count = listing.as_ref().map(|l| l.len() as i64);
    // The seeding backstop (issue #380): refuse to report success on an EMPTY
    // repository when a seed was armed. Catches the one path the source-side
    // gates cannot see — an earlier seed that initialized the backend and then
    // died, whose retry connects successfully and would otherwise report a no-op
    // over the half-initialized leftovers. Placed here so it covers every route
    // to "seed armed, nothing in the repository".
    //
    // It counts the `snapshot list --all` listing above — a seed-armed run
    // always lists. Every SEEDED snapshot belongs to the identity of the
    // cluster that WROTE it, and this is a TERMINAL decision about whether a
    // repository holds history, so it must rest on the unconditional `--all`
    // and never on plain `snapshot list`'s identity scoping (unscoped on kopia
    // 0.23.1, pinned by the `sync_to_seeds_*` integration test, but kopia's own
    // help reads as though it were scoped).
    if let Some(seed) = op.seed.as_ref() {
        let Some(all) = snapshot_count else {
            error!("spec.seed is set but the snapshot listing was skipped (kopiur bug)");
            return BootstrapResult::internal_inconsistency(
                "spec.seed is set but the snapshot listing was skipped; this is a kopiur bug",
            );
        };
        if kopiur_mover::bootstrap::seed_left_repository_empty(true, seed.allow_empty_source, all) {
            error!("spec.seed is set but this repository is initialized and holds zero snapshots");
            return BootstrapResult::seed_left_empty();
        }
    }
    // A `probe_only` run took no listing, so it has no catalog to prepare —
    // even with `scan_catalog` set — and must report no membership or bytes
    // (the controller leaves the prior catalog/stats untouched on `None`).
    let catalog = match (op.scan_catalog, listing) {
        (true, Some(listing)) => {
            let cap = kopiur_mover::bootstrap::window_cap(op.max_returned_snapshots);
            let prepared = kopiur_mover::bootstrap::prepare_catalog_entries(
                listing,
                op.catalog_foreign_prefilter_cluster.as_deref(),
                cap,
                digest_salt(),
            );
            log_catalog_preparation(&prepared, snapshot_count, cap);
            Some(prepared)
        }
        (true, None) | (false, _) => None,
    };

    // Index-blob health (best-effort, off the hot path): count the content-index
    // blobs so the controller can warn before maintenance falls far enough behind
    // to degrade backups. A read failure must never fail bootstrap — leave it
    // `None` and the controller keeps the prior count.
    let index_blob_count = match client.index_blob_count().await {
        Ok(n) => Some(n),
        Err(e) => {
            warn!(
                class = %e.class(),
                "could not read index blob count; skipping index-blob health for this run"
            );
            None
        }
    };

    let (snapshots, truncated, foreign_suffix_dropped, listed_ids, logical_bytes) = match catalog {
        Some(p) => (
            p.entries,
            p.truncated,
            p.foreign_suffix_dropped,
            p.listed_ids,
            Some(p.logical_bytes),
        ),
        None => (Vec::new(), false, 0, None, None),
    };
    BootstrapResult::ready(
        created,
        unique_id,
        snapshot_count,
        snapshots,
        truncated,
        foreign_suffix_dropped,
        index_blob_count,
    )
    .with_epoch(observed_epoch, epoch_error)
    .with_blob_retention(observed_blob_retention)
    // Issue #476: membership over the WHOLE listing + full-listing bytes, so the
    // controller can expire rows outside the capped window.
    .with_catalog_membership(listed_ids, logical_bytes)
    // MUST be present on every seed-armed success — including the
    // already-initialized no-op — or the controller reads the result as written
    // by a mover too old to understand `spec.seed` (issue #380).
    .with_seed(seed_outcome)
}
