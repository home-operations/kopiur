//! The `BootstrapRepository` flow: connect-first (adopt), create or seed only
//! when the pure init decision says so, then read identity, parameters and the
//! catalog into a [`BootstrapResult`] persisted for the controller.

pub(crate) mod init;
pub(crate) mod observe;
pub(crate) mod result;
pub(crate) mod seed;
pub(crate) mod server;

use kopiur_kopia::{ConnectSpec, KopiaClient, KopiaError, KopiaErrorClass};
use tracing::{error, info};

use kopiur_mover::bootstrap::{BootstrapInitAction, BootstrapResult, RecordedAs, SeedOutcome};
use kopiur_mover::error::{MoverError, Result};
use kopiur_mover::workspec::{BootstrapRepositoryOp, MoverWorkSpec};

use crate::flow::bootstrap::init::BootstrapProbe;
use crate::flow::bootstrap::init::{
    bootstrap_connect_probe, bootstrap_create_arm, bootstrap_declined, bootstrap_seed_arm,
};
use crate::flow::bootstrap::observe::{
    bootstrap_listing, prepare_catalog, read_index_blob_count, reconcile_parameters,
    restamp_existing_owner, seed_backstop,
};
use crate::flow::bootstrap::result::write_bootstrap_result;
use crate::flow::bootstrap::seed::SeedStep;
use crate::flow::bootstrap::server::run_server_bootstrap;
use crate::flow::connect::{OpenRepository, PreparedConnect};

/// Drive a `BootstrapRepository` run: connect/create, write the result to the
/// work-spec ConfigMap (so the controller can read it even on failure), and
/// translate success/failure into the process exit code.
pub(crate) async fn run_bootstrap_flow(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    connect: Result<PreparedConnect>,
    result_configmap: Option<&str>,
    kopia_binary: Option<&str>,
) -> Result<()> {
    info!(
        backend = spec.repository.kind_str(),
        auto_create = op.auto_create,
        repository = %spec.target_ref.name,
        "bootstrapping repository"
    );
    let result = match connect {
        Ok(PreparedConnect::Direct(connect)) => {
            run_bootstrap(client, spec, op, &connect, kopia_binary).await
        }
        Ok(PreparedConnect::Server(server)) => {
            run_server_bootstrap(client, spec, op, &server).await
        }
        Err(e) => BootstrapResult::from_mover_error(&e),
    };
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

/// The bootstrap routine for direct storage: connect-first (adopt an existing repo),
/// create only when gated by [`should_attempt_create`], then read identity + catalog.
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

    // A throttle the connection could not accept ends the bootstrap here — the
    // probe learned nothing about the backend, so there is no verdict to carry on
    // with.
    let probe =
        match bootstrap_connect_probe(client, &connect_spec, cache, op, &spec.throttle).await {
            Ok(p) => p,
            Err(result) => return *result,
        };
    let init = match apply_init_action(client, spec, op, &connect_spec, cache, kopia_binary, probe)
        .await
    {
        Ok(init) => init,
        Err(result) => return *result,
    };

    if !init.created {
        restamp_existing_owner(&init.repository, op, init.created, init.seeded).await;
    }

    let session = init.repository.reader();

    // One status read serves both the unique id and the epoch-parameter reconcile below —
    // it already sits after the create/connect and after the maintenance-owner block, which
    // is exactly where the mutable parameters can be applied.
    let status = match session.repository_status().await {
        Ok(s) => s,
        Err(e) => return BootstrapResult::failed(&e),
    };
    let unique_id = Some(status.unique_id_hex.clone());
    let (status, epoch_error) = reconcile_parameters(&init.repository, op, status).await;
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

    let listing = match bootstrap_listing(session, op).await {
        Ok(listing) => listing,
        Err(result) => return *result,
    };
    let snapshot_count = listing.as_ref().map(|l| l.len() as i64);
    if let Some(result) = seed_backstop(op, snapshot_count) {
        return result;
    }
    let catalog = prepare_catalog(op, RecordedAs::Policy, listing, snapshot_count);
    let index_blob_count = read_index_blob_count(session).await;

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
        init.created,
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
    .with_seed(init.seed_outcome)
}

/// How the first connect was answered: what this run initialized, and the
/// seed outcome it owes the controller.
struct InitOutcome {
    /// The repository, open and throttled.
    repository: OpenRepository,
    /// This run initialized the repository with `repository create`.
    created: bool,
    /// `seeded` is blob-mode seeding's counterpart to `created`: the repository
    /// was initialized (or finished) by this run, but by COPYING another
    /// cluster's storage rather than by `repository create`. It stays out of
    /// `created` on purpose (the controller's created-vs-connected event, and the
    /// create-time-only maintenance stamp, both key on a genuine create) and
    /// instead drives the unconditional owner restamp in
    /// [`restamp_existing_owner`] — the copied
    /// `kopia.maintenance` blob names the source cluster's operator, which under
    /// `OwnFormatsOnly` the normal self-heal would refuse to touch, yielding
    /// maintenance forever.
    seeded: bool,
    /// A successful connect over a NON-resuming armed seed is the documented
    /// standing no-op, and its outcome must be emitted even though nothing ran:
    /// the controller reads its presence as proof this mover image understood
    /// `spec.seed` at all. Computed up front so the invariant holds on every
    /// route out of the `match` in [`apply_init_action`]; the Seed arm overwrites it with what the
    /// seed actually did.
    seed_outcome: Option<SeedOutcome>,
}

/// ONE decision, exhaustive over its outcomes (issue #380): what this connect
/// is answered with. Proceed / Fail / Create / Seed. A terminal answer is the
/// [`BootstrapResult`] the whole bootstrap reports.
async fn apply_init_action(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    connect_spec: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    kopia_binary: Option<&str>,
    probe: BootstrapProbe,
) -> SeedStep<InitOutcome> {
    let BootstrapProbe {
        connected,
        local_initialized,
        uninitialized,
        already_initialized,
        action,
    } = probe;
    match action {
        // `Proceed` is only ever returned for a connect that succeeded (the ordinary
        // connect-to-existing path) and `Fail` for one that failed, so the connect's own
        // result carries the answer to both.
        BootstrapInitAction::Proceed | BootstrapInitAction::Fail => match connected {
            Ok(repository) => Ok(InitOutcome {
                repository,
                created: false,
                seeded: false,
                seed_outcome: already_initialized,
            }),
            Err(e) => Err(Box::new(bootstrap_declined(
                op,
                &spec.target_ref,
                &e,
                uninitialized,
            ))),
        },
        BootstrapInitAction::Create => {
            info!(
                class = ?connected.as_ref().err().map(KopiaError::class),
                "connect failed; attempting repository create"
            );
            let repository =
                bootstrap_create_arm(client, op, connect_spec, cache, &spec.throttle).await?;
            Ok(InitOutcome {
                repository,
                created: true,
                seeded: false,
                seed_outcome: already_initialized,
            })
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
                return Err(Box::new(BootstrapResult::internal_inconsistency(
                    "bootstrap_init_action selected Seed for a work spec that carries no spec.seed payload",
                )));
            };
            let (repository, created, outcome) = bootstrap_seed_arm(
                client,
                spec,
                op,
                seed,
                connect_spec,
                cache,
                kopia_binary,
                local_initialized,
            )
            .await?;
            Ok(InitOutcome {
                repository,
                created,
                seeded: !created,
                seed_outcome: Some(outcome),
            })
        }
    }
}
