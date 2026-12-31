//! What a connected bootstrap reads back from its repository: the maintenance
//! owner self-heal, the mutable-parameter reconcile, the snapshot listing and
//! the catalog prepared from it, and the index-blob count.

use kopiur_kopia::{DirectClient, DirectReadClient, ReadSession, Route};
use tracing::{error, info, warn};

use kopiur_mover::bootstrap::{BootstrapResult, ForeignPrefilter, RecordedAs};
use kopiur_mover::workspec::{BootstrapRepositoryOp, maintenance_restamp_target};

use crate::flow::bootstrap::result::{digest_salt, log_catalog_preparation};
use crate::flow::bootstrap::seed::SeedStep;
use crate::flow::connect::OpenRepository;

/// Self-heal a stale maintenance owner on connect-to-EXISTING. The stable,
/// lease-derived owner is only stamped on CREATE (`stamp_owner_on_new_repository` in
/// [`crate::flow::bootstrap::init`]); a repo created by an
/// older operator (or where that stamp failed) keeps kopia's auto-assigned
/// EPHEMERAL pod identity as the owner, so every later maintenance mover sees a
/// foreign owner and — with the default `takeoverPolicy: Never` — yields forever:
/// full maintenance never runs and index blobs accumulate ("too many index
/// blobs"). `maintenance set --owner` is NOT owner-gated (only `run` is), so we
/// re-stamp the stable owner here, making maintenance match without a manual
/// `takeoverPolicy: Force`. Best-effort — a failed read/stamp degrades to the
/// pre-existing Force-recovery path rather than failing the bootstrap.
///
/// Only called when this run did NOT `repository create`.
pub(crate) async fn restamp_existing_owner(
    repository: &OpenRepository,
    op: &BootstrapRepositoryOp,
    created: bool,
    seeded: bool,
) {
    let Some(desired) = op.maintenance_owner.as_deref() else {
        return;
    };
    match repository.reader().maintenance_info().await {
        Ok(info) => {
            if let Some(owner) = maintenance_restamp_target(
                created,
                seeded,
                Some(desired),
                op.restamp_policy,
                &op.maintenance_owner_aliases,
                &info.owner,
            ) {
                restamp_owner(repository, owner, &info.owner).await;
            }
        }
        Err(e) => warn!(
            class = %e.class(),
            "could not read maintenance owner to self-heal; continuing bootstrap"
        ),
    }
}

/// `maintenance set --owner` the stable owner over a stale one, best-effort.
async fn restamp_owner(repository: &OpenRepository, owner: &str, stale: &str) {
    let session = match repository {
        OpenRepository::ReadWrite(session) => session,
        // The controller sends no owner for a `mode: ReadOnly` repository.
        OpenRepository::ReadOnly(_) => {
            warn!(%owner, "not re-stamping the maintenance owner: the repository is connected read-only");
            return;
        }
    };
    match session.maintenance_set_owner(owner).await {
        Ok(()) => info!(
            %owner,
            stale = %stale,
            "re-stamped stale maintenance owner on existing repository"
        ),
        Err(e) => warn!(
            %owner,
            class = %e.class(),
            "could not re-stamp stale maintenance owner; maintenance may need takeoverPolicy=Force once"
        ),
    }
}

/// Reconcile the repository's mutable parameters against `spec.parameters`,
/// returning the status to mirror (re-read after a successful apply) and the
/// apply failure to surface, if any.
pub(crate) async fn reconcile_parameters(
    repository: &OpenRepository,
    op: &BootstrapRepositoryOp,
    mut status: kopiur_kopia::RepositoryStatus,
) -> (kopiur_kopia::RepositoryStatus, Option<String>) {
    let mut epoch_error: Option<String> = None;
    // Reconcile mutable repository parameters (#258). Applies on the connect-to-existing
    // branch as much as on a create — that is the point: `spec.parameters.epoch` is a
    // declaration about a LIVE repository, and the generation-bump re-bootstrap is what
    // delivers an edit to it.
    //
    // Best-effort, exactly like the maintenance-owner restamp ([`restamp_existing_owner`],
    // which `run_bootstrap` calls just before this): a bad parameter must not
    // fail the bootstrap and take an otherwise-healthy repository to `Failed`. The apply
    // stays visible either way — `status.parameters.epoch` mirrors what the repository
    // actually reports, so a failed apply shows up as drift from `spec` rather than as
    // silence.
    //
    // Only on drift. `set-parameters` rewrites the format blob and invalidates every other
    // kopia client's cached copy of it ("you must disconnect and re-connect all other Kopia
    // clients"), so an unconditional apply would churn the whole fleet on every bootstrap.
    let session = match repository {
        OpenRepository::ReadWrite(session) => session,
        // Admission rejects `mode: ReadOnly` + `spec.parameters`, and the controller does
        // not send them, so this says something only if both failed.
        OpenRepository::ReadOnly(_) => {
            if !op.epoch_parameters.is_empty() || op.blob_retention.is_some() {
                warn!("skipping repository set-parameters: this repository is connected read-only");
            }
            return (status, epoch_error);
        }
    };
    if let Some(args) = kopiur_mover::workspec::parameters_drift(
        &op.epoch_parameters,
        status.content_format.epoch_parameters.as_ref(),
        op.blob_retention.as_ref(),
        status.blob_retention.as_ref(),
    ) {
        (status, epoch_error) = apply_parameters(session, &args, status).await;
    }
    (status, epoch_error)
}

/// Apply drifted `spec.parameters` with one `kopia repository set-parameters`,
/// returning the status to mirror and the apply failure to surface, if any.
async fn apply_parameters(
    client: &DirectClient,
    args: &kopiur_kopia::client::SetParametersArgs,
    status: kopiur_kopia::RepositoryStatus,
) -> (kopiur_kopia::RepositoryStatus, Option<String>) {
    match client.repository_set_parameters(args).await {
        Ok(()) => {
            info!(
                flags = ?args.args(),
                "applied kopia repository set-parameters (spec.parameters drifted)"
            );
            // Re-read so the mirror reports what LANDED, not the pre-apply observation
            // — otherwise status would show drift immediately after converging. Only
            // on the drift path, so the steady state still costs one status call.
            (reread_status(client, status).await, None)
        }
        Err(e) => {
            // Best-effort, like the maintenance-owner restamp (`restamp_existing_owner`): a bad parameter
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
            let epoch_error = Some(format!(
                "kopia repository set-parameters failed ({}): {}. spec.parameters was not \
                 applied; status.parameters shows the live values. Fix: correct \
                 spec.parameters (for blobRetention, the bucket must support object \
                 lock)",
                e.class(),
                e
            ));
            (status, epoch_error)
        }
    }
}

/// Re-read `repository status` after a successful `set-parameters`; keeps the
/// pre-apply `status` (and warns) when the re-read fails.
async fn reread_status(
    client: &DirectReadClient,
    status: kopiur_kopia::RepositoryStatus,
) -> kopiur_kopia::RepositoryStatus {
    match client.repository_status().await {
        Ok(s) => s,
        Err(e) => {
            warn!(
                class = %e.class(),
                "set-parameters applied but re-reading status failed; \
                 status.parameters will lag until the next bootstrap"
            );
            status
        }
    }
}

/// The bootstrap's snapshot listing, or `None` for a `probe_only` run.
pub(crate) async fn bootstrap_listing<R: Route>(
    client: &ReadSession<R>,
    op: &BootstrapRepositoryOp,
) -> SeedStep<Option<Vec<kopiur_kopia::SnapshotListEntry>>> {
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
    // it (see `DirectReadClient::snapshot_list_all`). Complete snapshots only.
    let listing = if op.probe_only && op.seed.is_none() {
        None
    } else {
        match client.snapshot_list_all().await {
            Ok(l) => Some(l),
            Err(e) => return Err(Box::new(BootstrapResult::failed(&e))),
        }
    };
    Ok(listing)
}

/// The terminal result the seeding backstop demands, if any.
pub(crate) fn seed_backstop(
    op: &BootstrapRepositoryOp,
    snapshot_count: Option<i64>,
) -> Option<BootstrapResult> {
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
            return Some(BootstrapResult::internal_inconsistency(
                "spec.seed is set but the snapshot listing was skipped; this is a kopiur bug",
            ));
        };
        if kopiur_mover::bootstrap::seed_left_repository_empty(true, seed.allow_empty_source, all) {
            error!("spec.seed is set but this repository is initialized and holds zero snapshots");
            return Some(BootstrapResult::seed_left_empty());
        }
    }
    None
}

/// Prepare the catalog from the listing, when one was taken and scanning is on.
pub(crate) fn prepare_catalog(
    op: &BootstrapRepositoryOp,
    recorded_as: RecordedAs<'_>,
    listing: Option<Vec<kopiur_kopia::SnapshotListEntry>>,
    snapshot_count: Option<i64>,
) -> Option<kopiur_mover::bootstrap::PreparedCatalog> {
    // A `probe_only` run took no listing, so it has no catalog to prepare —
    // even with `scan_catalog` set — and must report no membership or bytes
    // (the controller leaves the prior catalog/stats untouched on `None`).
    match (op.scan_catalog, listing) {
        (true, Some(listing)) => {
            let cap = kopiur_mover::bootstrap::window_cap(op.max_returned_snapshots);
            let prepared = kopiur_mover::bootstrap::prepare_catalog_entries(
                listing,
                op.catalog_foreign_prefilter_cluster
                    .as_deref()
                    .map(|cluster| ForeignPrefilter {
                        cluster,
                        recorded_as,
                    }),
                cap,
                digest_salt(),
            );
            log_catalog_preparation(&prepared, snapshot_count, cap);
            Some(prepared)
        }
        (true, None) | (false, _) => None,
    }
}

/// The repository's content-index blob count, best-effort.
pub(crate) async fn read_index_blob_count(client: &DirectReadClient) -> Option<i64> {
    // Index-blob health (best-effort, off the hot path): count the content-index
    // blobs so the controller can warn before maintenance falls far enough behind
    // to degrade backups. A read failure must never fail bootstrap — leave it
    // `None` and the controller keeps the prior count.
    match client.index_blob_count().await {
        Ok(n) => Some(n),
        Err(e) => {
            warn!(
                class = %e.class(),
                "could not read index blob count; skipping index-blob health for this run"
            );
            None
        }
    }
}
