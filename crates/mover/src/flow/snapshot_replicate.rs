//! The `SnapshotReplicate` flow: logical replication between two repositories
//! under distinct kopia configs. The migrate/verify and copy-CR steps live in
//! [`migrate`].

pub(crate) mod migrate;

use kopiur_kopia::{ConnectOptions, ConnectSpec, DirectClient, DirectReadClient, KopiaError};
use tracing::{error, info};

use kopiur_mover::credentials;
use kopiur_mover::error::{MoverError, ReplicationError, Result};
use kopiur_mover::status::{
    SnapshotReplicationRunStats, patch_target_status, snapshot_replicate_failed_body,
    snapshot_replicate_ok_body, snapshot_replicate_success_message,
};
use kopiur_mover::two_repo::{apply_env_overlay, probe_persisted_password, required_env_password};
use kopiur_mover::workspec::{self, MoverWorkSpec, RepositoryAccess, SnapshotReplicateOp};

// The source volume is mounted by this constant; the connect below has to match it.
const _: () = assert!(matches!(
    SnapshotReplicateOp::SOURCE_ACCESS,
    RepositoryAccess::ReadOnly
));

use crate::flow::cache::cache_root;
use crate::flow::connect::{apply_repository_throttle, credential_staging_dir};
use crate::flow::snapshot_replicate::migrate::{srepl_migrate_and_verify, srepl_sync_and_prune};
use crate::{base_client_builder, spec_timeout};

/// PATCH a terminal failure body for a kopia-op failure in the snapshot
/// replication flow and return the typed error (non-zero exit → Job Failed).
pub(crate) async fn srepl_terminal_kopia(
    target: &workspec::TargetRef,
    op: kopiur_mover::error::KopiaOp,
    source: KopiaError,
) -> Result<()> {
    let err = MoverError::Kopia { op, source };
    patch_target_status(
        target,
        &snapshot_replicate_failed_body(&err.to_string(), None),
    )
    .await;
    error!(class = %err.kopia_class(), "{err}");
    Err(err)
}

/// PATCH a terminal failure body for a typed mover error in the snapshot
/// replication flow (with whatever run counters exist) and return it.
///
/// A [`MoverError::Kopia`] arriving here (a throttle application, say) carries a
/// `class` exactly like one going through [`srepl_terminal_kopia`], so it is
/// logged with the same structured field — otherwise whether the operator can
/// filter on `class` would depend on which helper the call site happened to
/// pick. Non-kopia errors have no class to report and log plainly.
pub(crate) async fn srepl_terminal(
    target: &workspec::TargetRef,
    err: MoverError,
    stats: Option<&SnapshotReplicationRunStats>,
) -> Result<()> {
    patch_target_status(
        target,
        &snapshot_replicate_failed_body(&err.to_string(), stats),
    )
    .await;
    match &err {
        MoverError::Kopia { .. } => error!(class = %err.kopia_class(), "{err}"),
        _ => error!("{err}"),
    }
    Err(err)
}

/// Drive a `SnapshotReplicate` run: logical (snapshot-level) replication via
/// `kopia snapshot migrate --source-config`, then dest-side copy-CR
/// reconciliation and pruning. PATCHes the `SnapshotReplication` `.status`.
///
/// Two kopia clients under DISTINCT config files (the source's password is
/// persisted beside its config — that is what migrate's source open reads):
///
/// - **source**: `srepl-source.config`, its own `KOPIA_CACHE_DIRECTORY`
///   (per-client env override; this client only ever opens the source).
/// - **dest** (the migrating client): `srepl-dest.config`,
///   `KOPIA_CACHE_DIRECTORY` REMOVED + `XDG_CACHE_HOME` isolation instead. A
///   process-wide cache-dir override applies to EVERY repository the process
///   opens, so migrate's source open would read the DESTINATION's cached
///   format blob and fail with "invalid repository password" — pinned by
///   `crates/kopia/tests/integration_migrate.rs`.
///
/// Per-run file locations for the two-repository replicate flow. Everything
/// lives under the writable cache emptyDir; the two config paths are what keep
/// the source and destination connections from clobbering each other.
pub(crate) struct SreplPaths {
    pub(crate) source_config: String,
    pub(crate) dest_config: String,
    pub(crate) source_cache: String,
    pub(crate) dest_xdg: String,
}

impl SreplPaths {
    pub(crate) fn new() -> Self {
        let base = kopiur_kopia::env::DEFAULT_CACHE_DIR;
        let caches = cache_root();
        let caches = caches.display();
        Self {
            source_config: format!("{base}/srepl-source.config"),
            dest_config: format!("{base}/srepl-dest.config"),
            source_cache: format!("{caches}/srepl-source-cache"),
            dest_xdg: format!("{caches}/srepl-dest-xdg"),
        }
    }
}

/// Steps 1–3 of the replicate flow: connect the SOURCE read-only with its
/// password persisted beside the config, then prove the persistence with the
/// no-env-password probe. Every failure PATCHes the terminal failed body
/// before returning, so callers just `?`.
///
/// Probe polarity (pinned by the M0 integration test): env KOPIA_PASSWORD WINS
/// over the persisted password on a normal open, while migrate's source open
/// reads the persisted password FIRST — so the only probe that proves migrate
/// will succeed is `repository status` with KOPIA_PASSWORD REMOVED.
pub(crate) async fn srepl_connect_source(
    spec: &MoverWorkSpec,
    source_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SreplPaths,
) -> Result<DirectReadClient> {
    use kopiur_mover::error::KopiaOp as Op;

    // Source creds are the ambient pod env (the work-spec `repository` IS the
    // source); file-based ones were materialized by `prepare_connect_spec`.
    let source_client = base_client_builder(kopia_binary, spec_timeout(spec))
        .env(kopiur_kopia::env::CONFIG_PATH_ENV, &paths.source_config)
        .env(kopiur_kopia::env::CACHE_DIRECTORY_ENV, &paths.source_cache)
        .build();
    let source = match source_client
        .repository_connect_readonly_with(
            source_connect,
            spec.cache,
            ConnectOptions {
                persist_credentials: true,
            },
        )
        .await
    {
        Ok(session) => session,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::SnapshotReplicateSourceConnect, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };

    // Cap the SOURCE read side on this connection. `snapshot migrate` reopens
    // this very config, and kopia persists the limits into it — that is the only
    // lever migrate has, since it carries no speed flags of its own. Applied
    // straight onto the read-only connect: `repository throttle set` is accepted
    // there (pinned by the kopia crate's integration test), so no read-write
    // flip is involved.
    //
    // Deliberately BEFORE the no-env-password probe below, not after: the probe's
    // whole job is to prove the config migrate will reopen is usable, so it
    // should see that config in its FINAL state — throttle limits written and
    // all — rather than a state no later step ever runs against.
    if let Err(e) = apply_repository_throttle(&source, &spec.throttle).await {
        srepl_terminal(&spec.target_ref, e, None).await?;
        unreachable!("srepl_terminal always errors");
    }

    let probed =
        probe_persisted_password(&source, &paths.source_config, Op::SourcePasswordProbe).await;
    if let Err(failed) = probed {
        let (err, msg) = *failed;
        patch_target_status(
            &spec.target_ref,
            &snapshot_replicate_failed_body(&msg, None),
        )
        .await;
        return Err(err);
    }
    Ok(source)
}

/// Step 4: build + connect the DESTINATION client (read-write). Creds arrive
/// KOPIUR_DEST_-prefixed (issue #200); file-based ones stage into a separate
/// dir; the kopia password rides the dedicated env name. The overlay sets what
/// the destination provides and UNSETS what it doesn't, so a source credential
/// can never leak into the destination auth. The migrate client must NOT carry
/// a process-wide cache-dir override (it poisons the source open — pinned by
/// the M0 integration test); per-repository cache isolation comes from
/// XDG_CACHE_HOME under the writable emptyDir instead. Failures PATCH the
/// terminal body before returning.
pub(crate) async fn srepl_connect_dest(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    kopia_binary: Option<&str>,
    paths: &SreplPaths,
) -> Result<DirectClient> {
    use kopiur_mover::error::KopiaOp as Op;

    let raw_env = |key: &str| std::env::var(key).ok();
    let mut dest = op.destination.to_connect_spec();
    if let Err(e) = credentials::materialize_with(
        &mut dest,
        &credential_staging_dir().join("srepl-dest"),
        &|key| credentials::dest_materialize_lookup(key, &raw_env),
    ) {
        srepl_terminal(&spec.target_ref, e, None).await?;
        unreachable!("srepl_terminal always errors");
    }
    let dest_password =
        match required_env_password(kopiur_mover::env::DEST_KOPIA_PASSWORD, |env_key| {
            ReplicationError::DestPasswordMissing { env_key }.into()
        }) {
            Ok(v) => v,
            Err(err) => {
                srepl_terminal(&spec.target_ref, err, None).await?;
                unreachable!("srepl_terminal always errors");
            }
        };
    let dest_builder = base_client_builder(kopia_binary, spec_timeout(spec))
        .env(kopiur_kopia::env::CONFIG_PATH_ENV, &paths.dest_config)
        .env_remove(kopiur_kopia::env::CACHE_DIRECTORY_ENV)
        .env("XDG_CACHE_HOME", &paths.dest_xdg)
        .env(kopiur_api::creds::KOPIA_PASSWORD_ENV, dest_password);
    let dest_client =
        apply_env_overlay(dest_builder, credentials::dest_env_overlay(&dest, &raw_env)).build();
    let destination = match dest_client.repository_connect(&dest, spec.cache).await {
        Ok(session) => session,
        Err(e) => {
            srepl_terminal_kopia(&spec.target_ref, Op::SnapshotReplicateDestConnect, e).await?;
            unreachable!("srepl_terminal_kopia always errors");
        }
    };
    // Cap the DESTINATION write side on ITS connection, from the op's own
    // `destinationThrottle` (the destination repository's `moverDefaults`
    // overlaid by `spec.migrate.throttle.destination`). kopia's limits are
    // per-connection, so the source's cap above says nothing here — this is the
    // block that keeps a migrate from saturating the off-site link it writes to.
    if let Err(e) = apply_repository_throttle(&destination, &op.destination_throttle).await {
        srepl_terminal(&spec.target_ref, e, None).await?;
        unreachable!("srepl_terminal always errors");
    }
    Ok(destination)
}

pub(crate) async fn run_snapshot_replicate_flow(
    spec: &MoverWorkSpec,
    op: &SnapshotReplicateOp,
    source_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
) -> Result<()> {
    info!(
        source_backend = spec.repository.kind_str(),
        destination_backend = op.destination.kind_str(),
        replication = %spec.target_ref.name,
        latest_only = op.latest_only,
        "replicating snapshots (logical)"
    );

    let paths = SreplPaths::new();
    let source_client = srepl_connect_source(spec, source_connect, kopia_binary, &paths).await?;
    let dest_client = srepl_connect_dest(spec, op, kopia_binary, &paths).await?;

    // 5–7. Enumerate + select + migrate + mandatory post-verify.
    let Some(mut run) =
        srepl_migrate_and_verify(spec, op, &source_client, &dest_client, &paths).await?
    else {
        return Ok(()); // NoIdentitiesMatched: ok body already patched.
    };
    let stats = &mut run.stats;

    // 8+9. Copy-CR reconciliation + pruning (extracted; PATCHes terminal
    // bodies itself — the flow just propagates).
    srepl_sync_and_prune(
        spec,
        op,
        &run.source_list,
        &run.selected,
        &run.dest_after,
        &run.missing,
        run.expected_len,
        stats,
    )
    .await?;

    // 10. Terminal success PATCH. observedGeneration stays 0 — the controller
    // heals it (and Ready) on its next pass; the success arm there must not
    // re-patch (the two-pass contract).
    patch_target_status(
        &spec.target_ref,
        &snapshot_replicate_ok_body(
            op.destination.kind_str(),
            &chrono::Utc::now(),
            stats,
            "ReplicationSucceeded",
            &snapshot_replicate_success_message(stats),
        ),
    )
    .await;
    info!(
        destination = op.destination.kind_str(),
        copied = stats.snapshots_copied,
        already_present = stats.already_present,
        pruned = stats.pruned,
        "snapshot replication succeeded"
    );
    Ok(())
}
