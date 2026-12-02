//! The seed SOURCE: its client, read-only connect + throttle, listing, and
//! (migrate mode) password checks.

use kopiur_kopia::{ConnectOptions, ConnectSpec, KopiaClient, KopiaError, KopiaErrorClass};
use tracing::{error, warn};

use kopiur_mover::bootstrap::BootstrapResult;
use kopiur_mover::credentials;
use kopiur_mover::error::{KopiaOp, MoverError};
use kopiur_mover::two_repo::{
    apply_env_overlay, probe_persisted_password, required_env_password, seed_probe_failure,
};
use kopiur_mover::workspec::{self, MoverWorkSpec};

use crate::flow::bootstrap::seed::{SeedPaths, SeedStep};
use crate::flow::connect::{apply_repository_throttle, credential_staging_dir};
use crate::{base_client_builder, spec_timeout};

/// An opened seed SOURCE: the client plus the connect spec it was opened with.
///
/// The spec travels with the client because the persisted-password probe has to
/// rebuild a SECOND client against the same source, and it needs the same
/// `KOPIUR_SEED_` credential overlay to do it — which is derived from the
/// backend, and only from the MATERIALIZED spec (file-based credentials were
/// staged into paths that the original wire spec does not carry).
pub(crate) struct SeedSource {
    pub(crate) client: KopiaClient,
    pub(crate) connect: ConnectSpec,
}

/// Builder for a client that talks to the seed SOURCE: its own config + cache,
/// plus the `KOPIUR_SEED_` credential overlay.
///
/// A builder rather than a finished client because two callers need the same
/// environment with a different password disposition — the connect SETS the
/// source's password, the persisted-password probe REMOVES it (see
/// [`seed_probe_source_password`]). Sharing the builder is what keeps the probe
/// from silently running with a different credential set than the connect, which
/// on a static-key backend would make it probe the wrong storage.
///
/// The overlay sets what the seed source provides and UNSETS what it does not,
/// so one of THIS repository's credentials (a stale `AWS_SESSION_TOKEN`, say)
/// can never silently authenticate the source read.
fn seed_source_builder(
    spec: &MoverWorkSpec,
    source: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
) -> kopiur_kopia::KopiaClientBuilder {
    let raw_env = |key: &str| std::env::var(key).ok();
    let builder = base_client_builder(kopia_binary, spec_timeout(spec))
        .env(kopiur_kopia::env::CONFIG_PATH_ENV, &paths.source_config)
        .env(kopiur_kopia::env::CACHE_DIRECTORY_ENV, &paths.source_cache);
    apply_env_overlay(builder, credentials::seed_env_overlay(source, &raw_env))
}

/// Build + connect the seed SOURCE client, read-only.
///
/// `password` is `None` in blob mode (the mirror shares THIS repository's
/// password, which is already ambient) and `Some(..)` in migrate mode (the
/// source is an independent repository with its own).
///
/// Read-only is not merely defensive: kopia persists the read-only bit into the
/// client config, so every later invocation on this connection is structurally
/// unable to mutate the source — which may well still be another cluster's live
/// off-site copy. Verified against kopia 0.23.1 that `repository sync-to` works
/// from a `--readonly` connect (sync-to only ever reads the connected side).
///
/// `--persist-credentials` writes the password beside the config, which is what
/// `snapshot migrate --source-config` reads in migrate mode; it is harmless in
/// blob mode and kept symmetrical so both arms share this function.
///
/// The connection is capped in place from the op's `replicaThrottle` right after
/// it opens — this is one of the connects that cannot go through
/// [`connect_and_throttle`], because a seed holds two repositories open under two
/// kopia configs and the work spec's own `throttle` belongs to the other one.
/// Empty in blob mode (no source repository CR to take `moverDefaults` from; its
/// caps ride `sync-to`'s own speed flags), so that arm spawns no kopia process.
pub(crate) async fn seed_connect_source(
    spec: &MoverWorkSpec,
    seed: &workspec::SeedOpSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
    password: Option<String>,
) -> SeedStep<SeedSource> {
    let raw_env = |key: &str| std::env::var(key).ok();
    // The seed source's file-based credentials (SFTP key, GCS/Gdrive JSON,
    // rclone.conf) arrive KOPIUR_SEED_-prefixed and stage into their own dir, so
    // they cannot overwrite this repository's already-materialized copies.
    let mut source = seed.from.connect().to_connect_spec();
    if let Err(e) = credentials::materialize_with(
        &mut source,
        &credential_staging_dir().join("seed"),
        &|key| credentials::seed_materialize_lookup(key, &raw_env),
    ) {
        error!(error = %e, "could not write the seed source credentials");
        return Err(Box::new(BootstrapResult::from_mover_error(&e)));
    }

    let mut builder = seed_source_builder(spec, &source, kopia_binary, paths);
    if let Some(p) = password {
        builder = builder.env(kopiur_api::creds::KOPIA_PASSWORD_ENV, p);
    }
    let client = builder.build();
    match client
        .repository_connect_with(
            &source,
            spec.cache,
            ConnectOptions {
                readonly: workspec::SeedOpSpec::SOURCE_ACCESS.connects_read_only(),
                persist_credentials: true,
            },
        )
        .await
    {
        Ok(()) => {}
        Err(e) => return Err(Box::new(seed_source_connect_failure(seed, &e))),
    }
    // Cap the REPLICA read side on this connection, from the op's own
    // `replicaThrottle` (the SOURCE repository's `moverDefaults.throttle`
    // overlaid by `spec.seed.migrate.throttle.source`). kopia's limits are
    // per-connection, so the cap the bootstrap put on THIS repository says
    // nothing here — and in migrate mode `snapshot migrate` reopens this very
    // config, which is the only lever it has (it carries no speed flags).
    // Applied straight onto the read-only connect: `repository throttle set` is
    // accepted there, so no read-write flip is involved.
    //
    // Deliberately BEFORE migrate mode's persisted-password probe: that probe's
    // whole job is to prove the config `snapshot migrate` will reopen is usable,
    // so it should see that config in its FINAL state — throttle limits written
    // and all.
    //
    // Terminal, like every other throttle application: proceeding would pull a
    // whole repository across exactly the link the user asked to protect, and a
    // seed is the largest read kopiur ever makes of a replica that is usually
    // still another cluster's live off-site copy.
    if let Err(e) = apply_repository_throttle(&client, &seed.replica_throttle).await {
        error!(class = %e.kopia_class(), "could not throttle the seed source connection");
        return Err(Box::new(BootstrapResult::from_mover_error(&e)));
    }
    Ok(SeedSource {
        client,
        connect: source,
    })
}

/// Classify a failed seed-source connect. Split out so the "the backend
/// answered and there is no repository here" verdict is one small, readable
/// decision rather than a branch inside the connect.
///
/// That distinction is the same one `run_bootstrap` draws for THIS repository's
/// backend, and for the same reason: a missing path / unbound mount also
/// classifies `NotFound` ("no such file or directory") and must surface as the
/// mount fault it is, not as a mirror that needs writing.
fn seed_source_connect_failure(seed: &workspec::SeedOpSpec, err: &KopiaError) -> BootstrapResult {
    if err.class() == KopiaErrorClass::NotFound
        && err
            .stderr_tail()
            .is_some_and(kopiur_kopia::notfound_is_uninitialized)
    {
        error!(source = %seed.source_description, "seed source holds no kopia repository");
        return BootstrapResult::seed_source_not_found();
    }
    error!(class = %err.class(), "seed source connect failed");
    BootstrapResult::failed(err)
}

/// List the seed source and apply the empty-source gate (`allowEmptySource`).
///
/// `snapshot list --all` deliberately. A mirror's snapshots belong to the
/// identities of the cluster that WROTE them, and this listing decides whether
/// the bootstrap fails — so it must not depend on kopia's source-less default.
/// On 0.23.1 a source-less `snapshot list` does return foreign identities
/// (verified; `--all` only narrows when a `<source>` positional is given), but
/// the flag name says otherwise and the gate would silently report every good
/// mirror as empty if that ever became true.
pub(crate) async fn seed_source_snapshots(
    seed: &workspec::SeedOpSpec,
    source_client: &KopiaClient,
) -> SeedStep<Vec<kopiur_kopia::SnapshotListEntry>> {
    let listing = match source_client.snapshot_list_all().await {
        Ok(l) => l,
        Err(e) => {
            error!(class = %e.class(), "could not list the seed source's snapshots");
            return Err(Box::new(BootstrapResult::failed(&e)));
        }
    };
    if listing.is_empty() {
        if !seed.allow_empty_source {
            error!(
                source = %seed.source_description,
                "seed source holds zero snapshots and spec.seed.allowEmptySource is false"
            );
            return Err(Box::new(BootstrapResult::seed_source_empty()));
        }
        warn!(
            source = %seed.source_description,
            "seed source holds zero snapshots; continuing because \
             spec.seed.allowEmptySource is true"
        );
    }
    Ok(listing)
}

/// The migrate-mode seed source's own kopia password, from its dedicated env
/// var. Without it the migrate would open the source with THIS repository's
/// password and fail as a confusing `AuthFailure` against a repository the
/// operator never touched.
pub(crate) fn seed_source_password() -> SeedStep<String> {
    required_env_password(kopiur_mover::env::SEED_KOPIA_PASSWORD, |env_key| {
        MoverError::SeedPasswordMissing { env_key }
    })
    .map_err(|err| {
        error!("{err}");
        Box::new(BootstrapResult::from_mover_error(&err))
    })
}

/// Prove the seed source's password was PERSISTED beside its config
/// ([`probe_persisted_password`]). Failing here rather than at the migrate
/// turns a mid-copy auth error into an up-front, explicable one.
pub(crate) async fn seed_probe_source_password(
    spec: &MoverWorkSpec,
    source_connect: &ConnectSpec,
    kopia_binary: Option<&str>,
    paths: &SeedPaths,
) -> SeedStep<()> {
    // Built from the SAME builder the connect used, so the probe carries the
    // seed source's `KOPIUR_SEED_` storage credentials too. It happens to work
    // without them today — kopia persists storage credentials into the config at
    // connect, so the probe's open reads them from there — but relying on that
    // would make the probe a different operation than the one it is standing in
    // for, and a backend whose credentials kopia does NOT persist would probe
    // this repository's storage instead of the source's. Only the PASSWORD
    // differs, and deliberately: see the probe-polarity note on
    // [`kopiur_mover::two_repo::probe_persisted_password`].
    probe_persisted_password(
        seed_source_builder(spec, source_connect, kopia_binary, paths),
        &paths.source_config,
        KopiaOp::SeedSourcePasswordProbe,
    )
    .await
    .map_err(|failed| {
        let (err, msg) = *failed;
        Box::new(seed_probe_failure(&err, msg))
    })
}
