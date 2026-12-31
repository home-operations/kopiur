//! Seeding a new repository from another one (issue #380): the per-run paths
//! and the blob / migrate dispatch. The source side lives in [`source`], the
//! local (destination) side in [`local`].

pub(crate) mod local;
pub(crate) mod source;

use kopiur_kopia::{ConnectSpec, KopiaClient};
use tracing::{error, info};

use kopiur_mover::bootstrap::{BootstrapResult, SeedOutcome};
use kopiur_mover::credentials;
use kopiur_mover::workspec::{self, BootstrapRepositoryOp, MoverWorkSpec};

use crate::flow::bootstrap::seed::local::{seed_create_and_connect_local, seed_migrate_and_verify};
use crate::flow::bootstrap::seed::source::{
    seed_connect_source, seed_probe_source_password, seed_source_password, seed_source_snapshots,
};
use crate::flow::cache::cache_root;

/// How a seed step reports failure: `Ok` on success, or the terminal
/// [`BootstrapResult`] the whole bootstrap reports.
///
/// BOXED because a `BootstrapResult` carries a whole catalog listing (~456
/// bytes even empty), and every seed step would otherwise pay that in its
/// `Result` on the success path too — `clippy::result_large_err`. One alias for
/// the entire seed layer so `?` composes across its steps without a per-call
/// conversion.
pub(crate) type SeedStep<T> = std::result::Result<T, Box<BootstrapResult>>;

/// Per-run file locations for a seeding bootstrap (issue #380). Everything
/// lives under the writable cache emptyDir; the separate config paths are what
/// keep the seed source's connection from clobbering this repository's.
///
/// Mirrors [`SreplPaths`] and for the same reasons, with one difference: a
/// blob-mode seed uses only the two `source_*` paths (its `sync-to` destination
/// is written to, never *connected*), while migrate mode needs all four —
/// it holds both repositories open at once.
pub(crate) struct SeedPaths {
    pub(crate) source_config: String,
    pub(crate) source_cache: String,
    pub(crate) local_config: String,
    pub(crate) local_xdg: String,
}

impl SeedPaths {
    pub(crate) fn new() -> Self {
        let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
        let caches = cache_root();
        let caches = caches.display();
        Self {
            source_config: format!("{base}/seed-source.config"),
            source_cache: format!("{caches}/seed-source-cache"),
            local_config: format!("{base}/seed-local.config"),
            local_xdg: format!("{caches}/seed-local-xdg"),
        }
    }
}

/// Blob-mode seed: `kopia repository sync-to` from the mirror backend into THIS
/// repository's (uninitialized) backend.
///
/// The credential flow is the INVERSE of replication's. There, the connected
/// side is the source and a `KOPIUR_DEST_`-prefixed overlay dresses the sync-to
/// destination. Here the connected side is the seed SOURCE (dressed with
/// `KOPIUR_SEED_` at the client level) and the sync-to writes into THIS
/// repository, so the per-invocation overlay restores this repository's own
/// plain credentials. Both directions rest on the same property: kopia persists
/// the connected repository's storage credentials into its config at connect, so
/// overlaying the plain names for a subprocess cannot disturb the read side.
///
/// The kopia PASSWORD is deliberately not overlaid: a `sync-to` copy is
/// byte-for-byte, so the seeded repository inherits the mirror's format and
/// password — which is why admission requires this repository's
/// `encryption.passwordSecretRef` to already carry the mirror's.
async fn run_seed_blob(
    spec: &MoverWorkSpec,
    seed: &workspec::SeedOpSpec,
    local_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
    local_initialized: bool,
) -> SeedStep<SeedOutcome> {
    info!(
        source = %seed.source_description,
        local_initialized,
        "seeding this repository from a mirror backend (kopia repository sync-to)"
    );
    let source = seed_connect_source(spec, seed, kopia_binary, paths, None).await?;
    let snapshot_count = seed_source_snapshots(seed, &source.client).await?.len() as i64;

    let raw_env = |key: &str| std::env::var(key).ok();
    let local_env = credentials::plain_env_overlay(local_connect, &raw_env);
    // `sync-to` is INCREMENTAL: kopia copies only the blobs the destination
    // lacks, so a resume picks up where the interrupted attempt stopped rather
    // than re-transferring the whole repository.
    if let Err(e) = source
        .client
        .repository_sync_to_with_env(
            local_connect,
            &seed.sync_options(local_initialized),
            &local_env,
        )
        .await
    {
        error!(class = %e.class(), "seed repository sync-to failed");
        return Err(Box::new(BootstrapResult::failed(&e)));
    }
    info!(
        snapshot_count,
        "seeded this repository's backend from the mirror"
    );
    Ok(SeedOutcome::performed(
        workspec::SeedModeSpec::Blob,
        seed.source_description.clone(),
        snapshot_count,
        // A blob copy moves storage, not manifests: there is no per-snapshot
        // copy count to report, and the controller reports the post-seed catalog
        // listing instead.
        None,
    ))
}

/// Migrate-mode seed: create THIS repository, then `kopia snapshot migrate`
/// every snapshot from the source repository CR into it.
///
/// Unlike blob mode this copies between two independently encrypted
/// repositories, so it creates the local repository first — honoring
/// `spec.create.{splitter,hash,encryption,ecc}` even though `create.enabled`
/// does not gate it (a seed is not the create fallback; it is the
/// initialization the user explicitly asked for).
///
/// Two kopia clients under DISTINCT config files, exactly like the snapshot
/// replication flow — see [`seed_create_and_connect_local`] for the cache
/// isolation rule that makes that work.
#[allow(clippy::too_many_arguments)]
async fn run_seed_migrate(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    seed: &workspec::SeedOpSpec,
    local_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
    local_initialized: bool,
) -> SeedStep<SeedOutcome> {
    info!(
        source = %seed.source_description,
        "seeding this repository from another repository (kopia snapshot migrate)"
    );
    // ORDER MATTERS: every source-side check runs BEFORE the local
    // `repository create`. A migrate that creates first and then fails on a
    // dead, mis-credentialed or empty source leaves an initialized-but-empty
    // repository behind — and the next bootstrap's connect would SUCCEED,
    // making the seed a no-op over the leftovers. Those are precisely the
    // retryable failures expected to recur, so they must not be able to
    // initialize anything. (`seed_left_repository_empty` in `run_bootstrap` is
    // the backstop for the windows this ordering cannot close — a copy killed
    // mid-flight after the create.)
    let source_password = seed_source_password()?;
    let source =
        seed_connect_source(spec, seed, kopia_binary, paths, Some(source_password)).await?;
    seed_probe_source_password(spec, &source.connect, kopia_binary, paths).await?;
    let source_list = seed_source_snapshots(seed, &source.client).await?;
    let local_client = seed_create_and_connect_local(
        client,
        spec,
        op,
        local_connect,
        kopia_binary,
        paths,
        local_initialized,
    )
    .await?;

    let migrate = seed.migrate.unwrap_or_default();
    let copied =
        seed_migrate_and_verify(&source.client, &local_client, paths, migrate, &source_list)
            .await?;
    info!(
        snapshot_count = source_list.len(),
        snapshots_copied = copied.present,
        damaged = copied.damaged,
        "seeded this repository from the source repository"
    );
    Ok(SeedOutcome::performed(
        workspec::SeedModeSpec::Migrate,
        seed.source_description.clone(),
        source_list.len() as i64,
        Some(copied.present),
    )
    .with_damaged_copies(copied.damaged))
}

/// Run the seed the work spec armed, dispatching on its source. Exhaustive over
/// [`workspec::SeedConnectSource`] — a new seed source cannot compile until its
/// execution is written.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_seed(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    seed: &workspec::SeedOpSpec,
    local_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    local_initialized: bool,
) -> SeedStep<SeedOutcome> {
    let paths = SeedPaths::new();
    if seed.resume {
        // TRUST CONTRACT. `resume: true` is an ASSERTION by the controller that
        // it previously started a seed of THIS repository and that seed did not
        // finish. The mover does not — cannot — independently verify it: from
        // here an interrupted seed's leftovers and a stranger's repository look
        // identical, and the only thing that distinguishes them is the durable
        // seed-attempt marker the controller stamps in status before creating a
        // seeding Job (issue #380 stage C3).
        //
        // What rides on that marker: a resuming MIGRATE writes into whatever
        // repository is at this backend, and a successful seed then re-stamps
        // its maintenance owner. If the flag were ever set for a repository this
        // operator never began seeding, the migrate would pour snapshots into a
        // stranger's repository and claim its maintenance. Blob mode is
        // structurally safer — kopia's own `sync-to` refuses a destination whose
        // format blob differs from the source's — but migrate has no such
        // backstop, so the marker is the ONLY guard. Never set `resume` from
        // anything weaker than that marker.
        info!(
            source = %seed.source_description,
            local_initialized,
            "resuming a seed a previous attempt did not finish"
        );
    }
    match &seed.from {
        workspec::SeedConnectSource::Backend(_) => {
            run_seed_blob(
                spec,
                seed,
                local_connect,
                kopia_binary,
                &paths,
                local_initialized,
            )
            .await
        }
        workspec::SeedConnectSource::Repository(_) => {
            run_seed_migrate(
                client,
                spec,
                op,
                seed,
                local_connect,
                kopia_binary,
                &paths,
                local_initialized,
            )
            .await
        }
    }
}
