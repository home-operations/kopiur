//! The bootstrap's first connect and its verdict: the probe, the decline
//! message, and the create / seed arms that initialize a repository.

use kopiur_kopia::{ConnectSpec, KopiaClient, KopiaError, KopiaErrorClass};
use tracing::{info, warn};

use kopiur_mover::bootstrap::{
    BootstrapInitAction, BootstrapResult, CreateGrant, SeedOutcome, bootstrap_init_action,
};
use kopiur_mover::workspec::{self, BootstrapRepositoryOp, MoverWorkSpec, ThrottleSpec};

use crate::flow::bootstrap::seed::{SeedStep, run_seed};
use crate::flow::connect::{ConnectFailure, OpenRepository, open_and_throttle};

/// Stamp the stable, lease-derived maintenance owner on a repository this run
/// just INITIALIZED (created, or migrate-seeded into a fresh create).
///
/// kopia auto-assigns the creating pod's EPHEMERAL identity as owner. Left
/// alone, every later maintenance mover sees a foreign owner and — with the
/// default `takeoverPolicy: Never` — yields forever: full maintenance never
/// runs and index blobs accumulate. Best-effort: a failed stamp degrades to the
/// pre-existing `takeoverPolicy: Force` recovery rather than failing the
/// bootstrap (degrade-not-crash).
async fn stamp_owner_on_new_repository(repository: &OpenRepository, owner: Option<&String>) {
    let Some(owner) = owner else { return };
    let session = match repository {
        OpenRepository::ReadWrite(session) => session,
        // The controller sends no owner for a `mode: ReadOnly` repository.
        OpenRepository::ReadOnly(_) => {
            warn!(%owner, "not setting the maintenance owner: the repository is connected read-only");
            return;
        }
    };
    match session.maintenance_set_owner(owner).await {
        Ok(()) => info!(%owner, "stamped maintenance owner on newly initialized repository"),
        Err(e) => warn!(
            %owner,
            class = %e.class(),
            "could not set the maintenance owner on the new repository; maintenance will \
             need takeoverPolicy=Force once"
        ),
    }
}

/// The [`BootstrapInitAction::Fail`] arm: turn a failed first connect into the
/// most accurate message available.
///
/// Three distinct decline reasons → three distinct messages:
/// * create opt-out (`auto_create` off, no seed) + a genuinely-absent
///   repository ⇒ the actionable "set `spec.create.enabled: true`": the
///   repository just needs initializing. Scoped to exactly that case — an
///   unreachable backend (`RepositoryUnavailable`) or a denied bucket
///   (`AccessDenied`) is NOT "uninitialized", and telling the user to enable
///   create there would be wrong advice.
/// * the SAME observable state, but the controller told us the block is the
///   once-`Ready` pin ([`CreateBlock::OnceReadyPinned`], issue #435) ⇒ the
///   re-initialize hint instead. "Enable create" is not just unhelpful here, it
///   is false: `spec.create.enabled` is usually already `true`, and what kopiur
///   is refusing to do is silently make an empty repository over a wiped one.
/// * everything else (a repository exists that we cannot open — auth/locked; an
///   access or permission problem; or create/seed blocked by the class) ⇒
///   surface the real kopia class. Recreating would mask it or risk a second
///   repository, and seeding would write another cluster's data over a state we
///   could not even read.
///
/// `target` supplies the kind/name/namespace the re-initialize command names —
/// they live on `MoverWorkSpec.target_ref`, not on the op.
pub(crate) fn bootstrap_declined(
    op: &BootstrapRepositoryOp,
    target: &kopiur_mover::workspec::TargetRef,
    err: &KopiaError,
    uninitialized: bool,
) -> BootstrapResult {
    if !op.auto_create
        && op.seed.is_none()
        && err.class() == KopiaErrorClass::NotFound
        && uninitialized
    {
        // Exhaustive over the block reason. `None` is a work spec written by a
        // controller older than #435, which only ever declined for the spec
        // opt-out — so it keeps the historical message.
        return match op.create_block {
            Some(kopiur_mover::workspec::CreateBlock::OnceReadyPinned { also_spec_disabled }) => {
                BootstrapResult::reinitialize_blocked(
                    kopiur_mover::bootstrap::reinitialize_blocked_message(
                        &target.kind,
                        &target.name,
                        // Cluster-scoped: `kubectl annotate clusterrepository -n ..`
                        // would not work, and `target_ref.namespace` here is the
                        // OPERATOR's namespace, not the object's.
                        (target.kind != "ClusterRepository").then_some(target.namespace.as_str()),
                        op.pinned_unique_id.as_deref().unwrap_or_default(),
                        also_spec_disabled,
                    ),
                )
            }
            Some(kopiur_mover::workspec::CreateBlock::SpecDisabled) | None => {
                BootstrapResult::not_initialized()
            }
        };
    }
    BootstrapResult::failed(err)
}

/// The [`BootstrapInitAction::Create`] arm: initialize an EMPTY repository here
/// (the pre-#380 `spec.create.enabled` fallback), reconnect, and stamp the
/// maintenance owner.
pub(crate) async fn bootstrap_create_arm(
    client: &KopiaClient,
    op: &BootstrapRepositoryOp,
    connect_spec: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    throttle: &ThrottleSpec,
) -> SeedStep<OpenRepository> {
    // `repository create` runs before any connection exists to throttle; it
    // writes one format blob, so there is nothing here for a bandwidth cap to
    // bound. The reconnect below is throttled like every other connect.
    if let Err(ce) = client
        .repository_create(connect_spec, cache, &op.create_options())
        .await
    {
        return Err(Box::new(BootstrapResult::failed(&ce)));
    }
    let repository = match open_and_throttle(
        client,
        connect_spec,
        cache,
        throttle,
        op.repository_access(),
    )
    .await
    {
        Ok(repository) => repository,
        Err(ce) => return Err(Box::new(ce.into_bootstrap_result())),
    };
    stamp_owner_on_new_repository(&repository, op.maintenance_owner.as_ref()).await;
    Ok(repository)
}

/// The [`BootstrapInitAction::Seed`] arm (issue #380): initialize this
/// repository from `spec.seed`'s source, then reconnect to it.
///
/// Returns `(repository, created, outcome)`. `created` is TRUE only for a migrate that
/// actually created the local repository this run — migrate mode into a backend
/// that was NOT already initialized. It then takes the ordinary create path,
/// including the create-time owner stamp.
///
/// The other two shapes report `seeded` instead, and both need the
/// unconditional owner RESTAMP that flag drives:
/// * **blob** (first seed or resume) — the copy carries the SOURCE cluster's
///   `kopia.maintenance` blob, so the repository arrives owned by an operator
///   that no longer exists;
/// * **a RESUMING migrate** — the repository was created by an earlier attempt
///   whose own stamp may never have run (that attempt died), leaving kopia's
///   ephemeral pod identity as owner. Nothing else would ever fix it, since
///   `created` is false on this pass.
///
/// So `seeded == !created` here by construction, and that is the honest
/// reading: "this run initialized or finished the repository, but not by
/// `repository create`".
#[allow(clippy::too_many_arguments)]
pub(crate) async fn bootstrap_seed_arm(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    seed: &workspec::SeedOpSpec,
    connect_spec: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    kopia_binary: Option<&str>,
    local_initialized: bool,
) -> SeedStep<(OpenRepository, bool, SeedOutcome)> {
    let outcome = run_seed(
        client,
        spec,
        op,
        seed,
        connect_spec,
        kopia_binary,
        local_initialized,
    )
    .await?;
    // Exhaustive: a new seed mode cannot compile until its create-vs-seed
    // classification — which decides how the maintenance owner is fixed up — is
    // decided here. A RESUMING migrate did not create anything this run (the
    // repository was already there), so it takes the connect-to-existing
    // restamp path like blob mode does.
    let created = match outcome.mode {
        workspec::SeedModeSpec::Blob => false,
        workspec::SeedModeSpec::Migrate => !local_initialized,
    };
    let repository = match open_and_throttle(
        client,
        connect_spec,
        cache,
        &spec.throttle,
        op.repository_access(),
    )
    .await
    {
        Ok(repository) => repository,
        Err(ce) => return Err(Box::new(ce.into_bootstrap_result())),
    };
    if created {
        stamp_owner_on_new_repository(&repository, op.maintenance_owner.as_ref()).await;
    }
    Ok((repository, created, outcome))
}

/// Everything the first bootstrap connect decided, gathered in one place.
pub(crate) struct BootstrapProbe {
    /// The opened repository, or the connect failure.
    pub(crate) connected: std::result::Result<OpenRepository, KopiaError>,
    /// Whether this repository's backend already holds a kopia format blob —
    /// true iff the connect opened it. This, NOT
    /// [`crate::workspec::SeedOpSpec::resume`], is what decides whether a seed
    /// initializes the backend or copies into an existing one: a marker-bearing
    /// repository whose backend turns out to be genuinely empty still needs the
    /// first-seed treatment.
    pub(crate) local_initialized: bool,
    /// Whether the failure was kopia's "repository not initialized", i.e. the
    /// backend ANSWERED and the format blob is absent. A missing path or unbound
    /// mount also classifies `NotFound` ("no such file or directory") but is a
    /// backend/mount fault — never an empty backend to create or seed over.
    pub(crate) uninitialized: bool,
    /// The standing-no-op seed outcome this connect owes the controller, if any.
    pub(crate) already_initialized: Option<SeedOutcome>,
    /// What to do about initializing the repository.
    pub(crate) action: BootstrapInitAction,
}

/// Perform the first bootstrap connect and classify it. The IO is the connect
/// itself; every judgement it feeds is the pure [`bootstrap_init_action`].
pub(crate) async fn bootstrap_connect_probe(
    client: &KopiaClient,
    connect_spec: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    op: &BootstrapRepositoryOp,
    throttle: &ThrottleSpec,
) -> SeedStep<BootstrapProbe> {
    // Exhaustive over the failure shapes: a CONNECT failure is the probe's raw
    // material (it decides initialized/uninitialized/create/seed), while a
    // THROTTLE failure ends the bootstrap here — the connection is open but
    // uncapped, and nothing about the backend has been learned that would
    // justify creating or seeding a repository over it.
    let connected = match open_and_throttle(
        client,
        connect_spec,
        cache,
        throttle,
        op.repository_access(),
    )
    .await
    {
        Ok(repository) => Ok(repository),
        Err(ConnectFailure::Connect(e)) => Err(e),
        Err(e @ ConnectFailure::Throttle(_)) => return Err(Box::new(e.into_bootstrap_result())),
    };
    let err = connected.as_ref().err();
    let local_initialized = err.is_none();
    let uninitialized = err
        .and_then(KopiaError::stderr_tail)
        .is_some_and(kopiur_kopia::notfound_is_uninitialized);
    let already_initialized = if local_initialized {
        let outcome = kopiur_mover::bootstrap::already_initialized_outcome(op.seed.as_ref());
        if let Some(o) = &outcome {
            info!(
                source = %o.source,
                "spec.seed is set but this repository is already initialized; nothing to seed"
            );
        }
        outcome
    } else {
        None
    };
    let action = bootstrap_init_action(
        op.seed.is_some(),
        op.seed.as_ref().is_some_and(|s| s.resume),
        // The typed grant: an acked re-initialize creates ONLY on a proven-empty
        // backend (wave 2, finding 1b); the wire pair is folded here, once.
        CreateGrant::from_flags(op.auto_create, op.create_via_reinit_ack),
        err.map(KopiaError::class),
        uninitialized,
    );
    Ok(BootstrapProbe {
        connected,
        local_initialized,
        uninitialized,
        already_initialized,
        action,
    })
}
