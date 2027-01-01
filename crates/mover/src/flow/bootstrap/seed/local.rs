//! The seed's LOCAL side in migrate mode: create + connect this repository,
//! run `snapshot migrate`, and the mandatory post-verify.

use kopiur_kopia::{
    ConnectSpec, DirectClient, DirectReadClient, KopiaClient, SnapshotMigrateOptions,
};
use tracing::{error, info};

use kopiur_mover::bootstrap::BootstrapResult;
use kopiur_mover::error::KopiaOp;
use kopiur_mover::replicate as srepl;
use kopiur_mover::workspec::{self, BootstrapRepositoryOp, MoverWorkSpec};

use crate::flow::bootstrap::seed::{SeedPaths, SeedStep};
use crate::flow::connect::connect_and_throttle;
use crate::{base_client_builder, spec_timeout};

/// `kopia repository create` for the repository a migrate seed writes into,
/// unless it is already there.
///
/// A RESUMING migrate writes into the repository a previous attempt created, so
/// there is nothing to create — and `repository create` against an existing
/// repository FAILS rather than adopting it, which would turn every resume into
/// a hard error. `snapshot migrate` is idempotent by `(identity, startTime)`, so
/// the copy that follows simply moves what is still missing.
async fn seed_create_local_if_absent(
    client: &KopiaClient,
    op: &BootstrapRepositoryOp,
    local_connect: &ConnectSpec,
    local_initialized: bool,
) -> SeedStep<()> {
    if local_initialized {
        info!("seed target repository already exists; skipping create");
        return Ok(());
    }
    match client
        .repository_create(
            local_connect,
            kopiur_kopia::CacheTuning::default(),
            &op.create_options(),
        )
        .await
    {
        // Dropped unthrottled: the copy runs on the connection its caller opens next.
        Ok(_) => Ok(()),
        Err(e) => {
            error!(class = %e.class(), "could not create the seed target repository");
            Err(Box::new(BootstrapResult::failed(&e)))
        }
    }
}

/// Create + connect THIS repository as the migrate destination.
///
/// The migrating client must NOT carry a process-wide `KOPIA_CACHE_DIRECTORY`:
/// that override applies to every repository the process opens, so migrate's
/// source open would read the LOCAL repository's cached format blob and fail
/// with "invalid repository password" (pinned by the replication integration
/// test). Cache isolation comes from `XDG_CACHE_HOME` instead.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn seed_create_and_connect_local(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    local_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
    local_initialized: bool,
) -> SeedStep<DirectClient> {
    seed_create_local_if_absent(client, op, local_connect, local_initialized).await?;
    let local_client = base_client_builder(kopia_binary, spec_timeout(spec))
        .env(kopiur_kopia::env::CONFIG_PATH_ENV, &paths.local_config)
        .env_remove(kopiur_kopia::env::CACHE_DIRECTORY_ENV)
        .env("XDG_CACHE_HOME", &paths.local_xdg)
        .build();
    // Connect AND cap, as one operation. THIS repository's own
    // `moverDefaults.throttle` goes on its own connection: a seed's local client
    // runs under a separate kopia config from the bootstrap client the probe
    // capped, and kopia's limits are per-config. `snapshot migrate` has no speed
    // flags of its own, so the limits persisted into this config are the ONLY cap
    // on the heaviest transfer kopiur performs. (The seed SOURCE's own cap is a
    // separate knob on a separate connection — `replicaThrottle`, applied in
    // `seed_connect_source`; kopia's limits never cross between the two.)
    match connect_and_throttle(&local_client, local_connect, spec.cache, &spec.throttle).await {
        Ok(session) => Ok(session),
        Err(e) => {
            let e = e.into_mover_error(KopiaOp::SeedLocalConnect);
            error!(class = %e.kopia_class(), "could not open a throttled connection to the seed target repository");
            Err(Box::new(BootstrapResult::from_mover_error(&e)))
        }
    }
}

/// What a migrate-mode seed left in this repository.
pub(crate) struct SeedCopied {
    /// Snapshots present after the copy.
    pub(crate) present: i64,
    /// How many of them lack files kopia could not read from the source.
    pub(crate) damaged: usize,
}

/// The MANDATORY post-verify for a migrate-mode seed: how many snapshots
/// arrived, or the incomplete-seed failure.
///
/// Mandatory because kopia's per-source migration goroutines only LOG their
/// errors — exit 0 does not mean every snapshot arrived, so the destination
/// listing is the only honest success signal. Pure over the two listings, so
/// the correspondence is unit-testable without kopia; everything in the source
/// is selected (a seed has no identity selection), which is what lets the
/// replication helpers verify the full copy.
fn seed_migrate_verify(
    source_list: &[kopiur_kopia::SnapshotListEntry],
    local_after: &[kopiur_kopia::SnapshotListEntry],
    selected: &std::collections::BTreeSet<srepl::IdentityTriple>,
    latest_only: bool,
    report: &kopiur_kopia::MigrateReport,
) -> SeedStep<SeedCopied> {
    let missing = srepl::missing_after_migrate(source_list, selected, local_after, latest_only);
    if !missing.is_empty() {
        let expected = srepl::expected_keys(source_list, selected, latest_only);
        error!(
            missing = missing.len(),
            expected = expected.len(),
            "seed migrate is incomplete"
        );
        return Err(Box::new(BootstrapResult::seed_incomplete(
            missing.len(),
            expected.len(),
            &srepl::missing_sample(&missing, kopiur_mover::error::MISSING_SAMPLE_CAP),
            &kopiur_mover::error::migrate_problems(report),
        )));
    }
    // Not a failure: a partial snapshot beats none when the source is lost, and
    // a retry would find it "already migrated". But it must not pass in silence.
    let damaged = srepl::damaged_copies(source_list, selected, local_after);
    srepl::warn_damaged(&damaged);
    // CUMULATIVE, not copied-by-this-run: this counts what is PRESENT after the
    // migrate. On a first seed the repository was empty beforehand, so the two
    // readings coincide. On a RESUME the destination already held the previous
    // attempt's partial copy, and this number includes it.
    //
    // Chosen deliberately over a before/after delta. `status.seed.snapshotsCopied`
    // answers "how much of the source is here now", which is what someone
    // watching a recovery wants and what stays meaningful across however many
    // attempts it took; a per-run delta would report a small number on the run
    // that finally completed the copy. It also costs no extra listing.
    Ok(SeedCopied {
        present: srepl::dest_keys(local_after, selected).len() as i64,
        damaged: damaged.len(),
    })
}

/// Run the migrate itself, then the mandatory post-verify. Returns how many
/// snapshots arrived.
///
/// Kept together because they are one indivisible step: `kopia snapshot
/// migrate` exits 0 even when a per-source migration failed (its goroutines
/// only LOG their errors), so a migrate whose result was not verified against
/// the destination listing has told you nothing.
///
/// Policies are copied and kopia's own retention is pinned off first: a migrate
/// applies this repository's retention while it runs, and would delete snapshots
/// it had just copied (#935).
pub(crate) async fn seed_migrate_and_verify(
    source_client: &DirectReadClient,
    local_client: &DirectClient,
    paths: &SeedPaths,
    migrate: workspec::SeedMigrateSpec,
    source_list: &[kopiur_kopia::SnapshotListEntry],
) -> SeedStep<SeedCopied> {
    let selected = srepl::select_identities(&[], &[], source_list);
    if let Err(e) = srepl::prepare_destination_policies(
        source_client,
        local_client,
        migrate.policies,
        srepl::PolicyCopyScope::AllPolicies,
        &selected,
    )
    .await
    {
        error!(class = %e.kopia_class(), "could not prepare this repository's policies for the seed: {e}");
        return Err(Box::new(BootstrapResult::from_mover_error(&e)));
    }
    let report = match local_client
        .snapshot_migrate(&SnapshotMigrateOptions {
            source_config_path: paths.source_config.clone(),
            // A seed copies the WHOLE source, as listed: unlike a
            // SnapshotReplication it has no identity selection, because recovering
            // a subset of a disaster-recovery mirror is not a thing anyone asks for.
            sources: srepl::sources_to_migrate(&selected),
            latest_only: migrate.latest_only,
            parallel: migrate.parallel,
        })
        .await
    {
        Ok(report) => report,
        Err(e) => {
            error!(class = %e.class(), "seed snapshot migrate failed");
            return Err(Box::new(BootstrapResult::failed(&e)));
        }
    };
    let local_after = match local_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            error!(class = %e.class(), "could not list this repository after the seed migrate");
            return Err(Box::new(BootstrapResult::failed(&e)));
        }
    };
    seed_migrate_verify(
        source_list,
        &local_after,
        &selected,
        migrate.latest_only,
        &report,
    )
}
