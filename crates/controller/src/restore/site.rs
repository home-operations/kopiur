//! Where a populator restore's artifacts live (in-namespace vs. central) and the
//! commit of that placement onto the `Restore`.

use super::*;

/// What [`commit_populate_site`] decided about the `Restore` to continue with.
pub(super) enum SiteCommit {
    /// Nothing to commit; continue with the reconcile's own `Restore`.
    Unchanged,
    /// Continue with this `Restore`: a live read, carrying the central pin when
    /// one exists or was just written.
    Carried(Box<Restore>),
    /// Stop this pass (the `Restore` is gone or being deleted).
    Stop(Action),
}

/// Where one populator restore's artifacts (prime PVCs, mover Jobs) live, and
/// how to tell them from another run's.
///
/// In the Restore's own namespace the artifacts are found by name, as always.
/// In the operator namespace (a central restore) names are not enough: every
/// tenant's artifacts are there, and a Restore's name is tenant-chosen. There an
/// artifact is only ever read as present, or deleted, when it carries this
/// Restore's UID label.
pub(super) struct ArtifactScope {
    site: io::RestoreSite,
    /// The namespace the artifacts live in.
    namespace: String,
    restore_uid: String,
}

impl ArtifactScope {
    /// The scope `restore` pinned (see [`io::RestoreSite`]).
    pub(super) fn of(restore: &Restore, namespace: &str) -> Self {
        let site = io::RestoreSite::pinned(restore.status.as_ref());
        Self {
            namespace: site.namespace(namespace).to_string(),
            restore_uid: restore.uid().unwrap_or_default(),
            site,
        }
    }

    pub(super) fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Whether an object found under one of this restore's artifact names is
    /// this restore's.
    pub(super) fn owns(&self, meta: &kube::core::ObjectMeta) -> bool {
        !self.site.is_foreign(meta, &self.restore_uid)
    }

    pub(super) fn is_central(&self) -> bool {
        match self.site {
            io::RestoreSite::InNamespace => false,
            io::RestoreSite::Central { .. } => true,
        }
    }
}

/// Whether an (unpinned, so in-namespace) populator restore has already begun
/// work beside its claims. Such a restore keeps that site even if its
/// repository has since been switched to central execution, and it never needs
/// the site decision again.
///
/// The evidence must outlast the artifacts: a finished claim's record no longer
/// names its prime PVC or Job. So it is any of:
/// - an owned prime PVC standing in the namespace;
/// - a claim record that names a prime PVC or a Job, or whose phase is past
///   `Pending` (it populated, bound, or failed there);
/// - a pre-fan-out status, which has no claim records but a top-level phase
///   past `Pending`.
///
/// A record that only reports a wait created nothing and decides nothing.
pub(super) fn populate_started_in_namespace(
    status: Option<&kopiur_api::RestoreStatus>,
    in_namespace_primes: bool,
) -> bool {
    if in_namespace_primes {
        return true;
    }
    let Some(status) = status else {
        return false;
    };
    let claim_started = |c: &kopiur_api::RestoreClaimStatus| {
        c.pvc_prime.is_some()
            || c.job.is_some()
            || match c.phase.as_ref() {
                None | Some(RestoreClaimPhase::Pending) => false,
                Some(
                    RestoreClaimPhase::Populating
                    | RestoreClaimPhase::Rebinding
                    | RestoreClaimPhase::Populated
                    | RestoreClaimPhase::AlreadyBound
                    | RestoreClaimPhase::Failed
                    | RestoreClaimPhase::Unknown(_),
                ) => true,
            }
    };
    let legacy_started = status.claims.is_empty()
        && match status.phase.as_ref() {
            None | Some(RestorePhase::Pending | RestorePhase::Resolving) => false,
            Some(
                RestorePhase::Restoring
                | RestorePhase::Completed
                | RestorePhase::Failed
                | RestorePhase::Unknown(_),
            ) => true,
        };
    legacy_started || status.claims.values().any(claim_started)
}

/// Decide, and COMMIT, where an unpinned populator restore runs.
///
/// Only a restore that is about to create its first artifact has anything to
/// decide: one with claimants, no pin, and nothing created beside them yet. For
/// that restore the cached object is confirmed against the API server first: a
/// cache that lags this restore's own pin would otherwise let a repository
/// `execution` change start a second mover beside the claims.
///
/// A central restore gets the cleanup finalizer FIRST and the pin second, both
/// before anything is created in the operator namespace: its artifacts cannot
/// carry an owner reference, so the finalizer is the only thing that reaps them
/// when the `Restore` is deleted.
pub(super) async fn commit_populate_site(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    claimants: &Claimants,
) -> Result<SiteCommit> {
    let namespace = restore.namespace().unwrap_or_default();
    let cached = io::RestoreSite::pinned(restore.status.as_ref());
    if matches!(cached, io::RestoreSite::Central { .. })
        || claimants.consumers.is_empty()
        || populate_started_in_namespace(restore.status.as_ref(), !claimants.primes.is_empty())
    {
        return Ok(SiteCommit::Unchanged);
    }
    let Some(live) = api.get_opt(name).await? else {
        return Ok(SiteCommit::Stop(Action::await_change()));
    };
    if live.metadata.deletion_timestamp.is_some() {
        return Ok(SiteCommit::Stop(Action::await_change()));
    }
    let pinned = io::RestoreSite::pinned(live.status.as_ref());
    let started = populate_started_in_namespace(live.status.as_ref(), !claimants.primes.is_empty());
    // The repository's mode is only consulted for a restore that could still
    // take it; an unresolvable repository decides nothing (the claims report it).
    let mode = match (&pinned, started) {
        (io::RestoreSite::Central { .. }, _) | (io::RestoreSite::InNamespace, true) => {
            kopiur_api::ExecutionMode::InNamespace
        }
        (io::RestoreSite::InNamespace, false) => {
            match restore_repository_ref(ctx, &live, &namespace).await? {
                RepoRefLookup::Derived(rref, base_ns) => {
                    match io::repository_execution_cached(ctx, &rref, &base_ns).await {
                        Ok(mode) => mode,
                        Err(Error::MissingDependency(_)) => kopiur_api::ExecutionMode::InNamespace,
                        Err(e) => return Err(e),
                    }
                }
                RepoRefLookup::SnapshotRowMissing
                | RepoRefLookup::ReferentMissing { .. }
                | RepoRefLookup::NotDerivable => kopiur_api::ExecutionMode::InNamespace,
            }
        }
    };
    if !io::restore_wants_central(&pinned, mode, started) {
        return Ok(SiteCommit::Carried(Box::new(live)));
    }
    if matches!(pinned, io::RestoreSite::Central { .. }) {
        // Pinned by an earlier pass the cache had not caught up with.
        return Ok(SiteCommit::Carried(Box::new(live)));
    }
    let Some(central) = ctx
        .operator_namespace
        .as_deref()
        .filter(|ns| !ns.is_empty())
    else {
        return Err(Error::Validation(
            "the repository sets `execution.mode: Central`, but the operator does not know its \
             own namespace. Fix: set the `KOPIUR_NAMESPACE` environment variable on the \
             controller (the Helm chart sets it), or remove `execution` from the \
             ClusterRepository"
                .into(),
        ));
    };
    io::ensure_finalizer(
        api,
        &live,
        kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER,
    )
    .await?;
    io::patch_status(
        api,
        name,
        serde_json::json!({ "execution": { "namespace": central } }),
    )
    .await?;
    let mut carried = live;
    carried
        .metadata
        .finalizers
        .get_or_insert_with(Vec::new)
        .push(kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER.to_string());
    carried
        .status
        .get_or_insert_with(Default::default)
        .execution = Some(kopiur_api::RestoreExecutionStatus {
        namespace: central.to_string(),
    });
    tracing::info!(%namespace, restore = %name, %central, "populator: running centrally");
    Ok(SiteCommit::Carried(Box::new(carried)))
}

/// The LIVE prime PVCs a central restore owns, by name: the operator-namespace
/// counterpart of the `primes` half of [`claiming_pvcs`]. Selected by the
/// `Restore`'s UID label, which stands in for the owner reference a
/// cross-namespace object cannot carry, and by the prime's `op` label: the
/// restore's persistent cache PVCs carry the UID label too.
pub(super) async fn central_primes(
    ctx: &Context,
    central_ns: &str,
    restore_uid: &str,
) -> Result<std::collections::BTreeSet<String>> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let pvc_api: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), central_ns);
    let selector = central_primes_selector(restore_uid);
    Ok(pvc_api
        .list(&kube::api::ListParams::default().labels(&selector))
        .await?
        .items
        .into_iter()
        .filter(|pvc| pvc.metadata.deletion_timestamp.is_none())
        .map(|pvc| pvc.name_any())
        .collect())
}

/// The label selector of [`central_primes`]. Pure.
pub(super) fn central_primes_selector(restore_uid: &str) -> String {
    format!(
        "{}={restore_uid},{}={}",
        io::CENTRAL_RESTORE_UID_LABEL,
        crate::consts::OP_LABEL,
        crate::consts::OP_RESTORE_POPULATE
    )
}

/// Run the central cleanup finalizer of a deleted `Restore`: delete its prime
/// PVCs, cache PVCs and mover Jobs in the operator namespace, then release it.
///
/// The pin is read LIVE. The finalizer is added before the pin, so a cached
/// object can show the finalizer without it; a restore that has the finalizer
/// and truly no pin never created anything.
pub(super) async fn finalize_central_restore(
    restore: &Restore,
    ctx: &Context,
    api: &Api<Restore>,
    name: &str,
) -> Result<Action> {
    let finalizer = kopiur_api::consts::RESTORE_CENTRAL_CLEANUP_FINALIZER;
    if !restore.finalizers().iter().any(|f| f == finalizer) {
        return Ok(Action::await_change());
    }
    let Some(live) = api.get_opt(name).await? else {
        return Ok(Action::await_change());
    };
    if let io::RestoreSite::Central { namespace } = io::RestoreSite::pinned(live.status.as_ref()) {
        io::reap_central_restore(&ctx.client, &namespace, &live.uid().unwrap_or_default()).await?;
    }
    io::remove_finalizer(api, &live, finalizer).await?;
    Ok(Action::await_change())
}
