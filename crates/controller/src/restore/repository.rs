//! Resolving the repository a restore connects to, and the mover's view of it
//! (connect spec, repository volume).

use super::*;

use kopiur_api::repository::CatalogVisibility;

/// Whether this restore's repository asks for central execution, on an install
/// that can provide it. A repository that cannot be resolved decides nothing:
/// the restore then proceeds as a direct restore, which reports it.
pub(super) async fn restore_repository_is_central(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
) -> Result<bool> {
    if io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    )
    .is_err()
    {
        return Ok(false);
    }
    let mode = match restore_repository_ref(ctx, restore, namespace).await? {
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
    };
    Ok(match mode {
        kopiur_api::ExecutionMode::Central => true,
        kopiur_api::ExecutionMode::InNamespace => false,
    })
}

/// Resolve the repository a restore targets: explicit `spec.repository`, or
/// derived from the source — the snapshotRef'd Snapshot's pinned/owning
/// repository, or the fromPolicy policy's repository. Only `source.identity`
/// has nothing to derive from and requires the explicit field.
pub(super) async fn resolve_restore_repository(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
) -> Result<ResolvedRepository> {
    // FromPolicy: the policy's repository SET governs (multi-repo fan-out,
    // #368). The pure selection rule is shared with the M9 webhook mirror
    // (`kopiur_api::snapshot_policy::select_restore_repository`):
    // - explicit `spec.repository` must be a MEMBER of the set (audit m4 — a
    //   typo'd ref must not silently read a repository the recipe never wrote
    //   to), and resolves relative to the RESTORE's namespace as an explicit
    //   ref always has;
    // - no explicit + single-repo → the policy's one ref (as before, resolved
    //   in the policy's namespace);
    // - no explicit + multi-repo → fail closed, naming every valid choice.
    if let RestoreSource::FromPolicy(c) = &restore.spec.source {
        use kopiur_api::SnapshotPolicy;
        let cfg_ns = c.namespace.as_deref().unwrap_or(namespace);
        let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
        let config = cfg_api.get_opt(&c.name).await?.ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {cfg_ns}/{}", c.name))
        })?;
        let selected = kopiur_api::snapshot_policy::select_restore_repository(
            &config.spec,
            &c.name,
            cfg_ns,
            restore.spec.repository.as_ref(),
            namespace,
        )
        .map_err(|e| Error::Validation(e.to_string()))?;
        let base_ns = if restore.spec.repository.is_some() {
            namespace
        } else {
            cfg_ns
        };
        // Tenancy (#677): an explicit ref is this Restore's own consumption (its
        // namespace is gated); the policy's ref is the policy's (its namespace).
        io::ensure_consumer_tenancy(ctx, &selected, base_ns).await?;
        // Launch-side (restore mover inputs) — store-backed point read (#382 M2).
        return io::resolve_repository_ref_cached(ctx, &selected, base_ns).await;
    }
    // Explicit `spec.repository` wins for the other sources. Honors `kind`
    // (namespaced vs. ClusterRepository) via the shared resolver (ADR §5.5).
    if let Some(rref) = &restore.spec.repository {
        // Tenancy (#677): the same gate admission applies to `spec.repository`.
        io::ensure_consumer_tenancy(ctx, rref, namespace).await?;
        return io::resolve_repository_ref_cached(ctx, rref, namespace).await;
    }
    // SnapshotRef: derive from the referenced Snapshot (pinned resolved
    // repository for produced, owning repository for discovered).
    if let RestoreSource::SnapshotRef(sref) = &restore.spec.source {
        let snap_ns = sref.namespace.as_deref().unwrap_or(namespace);
        let snap_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), snap_ns);
        let snap = snap_api
            .get_opt(&sref.name)
            .await?
            .ok_or_else(|| Error::MissingDependency(format!("Snapshot {snap_ns}/{}", sref.name)))?;
        let rref = repository_ref_from_snapshot(&snap).ok_or_else(|| {
            Error::Validation(format!(
                "cannot find the repository for Snapshot {snap_ns}/{}. Fix: set \
                 spec.repository on the Restore",
                sref.name
            ))
        })?;
        // Resolved relative to the SNAPSHOT's namespace (an absent ref
        // namespace means "same as the snapshot", not "same as the restore").
        return io::resolve_repository_ref_cached(ctx, &rref, snap_ns).await;
    }
    Err(Error::Validation(
        "a restore with source.identity needs spec.repository set".into(),
    ))
}

/// What a missing snapshot means for `restore` ([`effective_on_missing`]). Reads the
/// repository only when the answer depends on it: an explicit setting always wins, and
/// only `fromPolicy` has a default that differs.
pub(super) async fn on_missing_for(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    cache: &mut PassCache,
) -> Result<OnMissingSnapshot> {
    let explicit = restore
        .spec
        .policy
        .as_ref()
        .and_then(|p| p.on_missing_snapshot);
    let visibility = match (&restore.spec.source, explicit) {
        (RestoreSource::FromPolicy(from), None) => {
            let referents = cache
                .policy_referents(ctx, restore, namespace, from)
                .await?;
            CatalogVisibility::for_route(&referents.repo.route()?)
        }
        (RestoreSource::FromPolicy(_), Some(_))
        | (RestoreSource::SnapshotRef(_) | RestoreSource::Identity(_), _) => {
            CatalogVisibility::Full
        }
    };
    Ok(effective_on_missing(
        explicit,
        &restore.spec.source,
        visibility,
    ))
}

/// The [`RepositoryRef`] a restore's mover will connect to, plus the namespace the
/// ref resolves relative to — WITHOUT resolving the repository object itself. The
/// readiness gate's cheap peer of [`resolve_restore_repository`], sharing its
/// derivation rule (explicit `spec.repository` wins; `snapshotRef`/`fromPolicy`
/// derive from the referent; a raw `identity` source has nothing to derive from).
///
/// Returns a [`RepoRefLookup`], not an `Option`: "the ref cannot be determined"
/// is several different situations and they do NOT get the same treatment
/// (issue #393 — the old `Option` collapsed a `SnapshotPolicy` that was never
/// applied together with a snapshot row the restore is legitimately waiting for,
/// and let the gate fall through unverified for both). Each `get_opt` result is
/// matched rather than chained through `and_then`, so "row missing" stays
/// distinct from "row present but underivable"; the classification itself is
/// pure and unit-tested ([`classify_snapshot_lookup`], [`classify_policy_lookup`]).
///
/// Still deliberately NON-FATAL: nothing here errors. The gate decides what each
/// shape means.
pub(super) async fn restore_repository_ref(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
) -> Result<RepoRefLookup> {
    if let Some(rref) = &restore.spec.repository {
        return Ok(RepoRefLookup::Derived(rref.clone(), namespace.to_string()));
    }
    match &restore.spec.source {
        RestoreSource::SnapshotRef(sref) => {
            // Resolved relative to the SNAPSHOT's namespace (an absent ref
            // namespace means "same as the snapshot", not "same as the restore")
            // — the same base `resolve_restore_repository` uses.
            let snap_ns = sref.namespace.as_deref().unwrap_or(namespace);
            let snap_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), snap_ns);
            let snap = snap_api.get_opt(&sref.name).await?;
            Ok(classify_snapshot_lookup(snap.as_ref(), snap_ns))
        }
        RestoreSource::FromPolicy(c) => {
            use kopiur_api::SnapshotPolicy;
            let cfg_ns = c.namespace.as_deref().unwrap_or(namespace);
            let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
            let cfg = cfg_api.get_opt(&c.name).await?;
            Ok(classify_policy_lookup(cfg.as_ref(), cfg_ns, &c.name))
        }
        // A raw identity source has nothing to derive from, and `spec.repository`
        // is REQUIRED for it (checked above and refused downstream): a spec
        // problem, never a missing object.
        RestoreSource::Identity(_) => Ok(RepoRefLookup::NotDerivable),
    }
}

/// The repository to pin in `status.resolved.repository`: the one the source
/// resolves to, with its namespace filled in, so the pin reads the same from
/// anywhere. `None` when the source names no single repository, which the launch
/// then refuses with the reason.
pub(super) async fn pinned_repository(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
) -> Result<Option<kopiur_api::common::RepositoryRef>> {
    match restore_repository_ref(ctx, restore, namespace).await? {
        RepoRefLookup::Derived(rref, base_ns) => {
            let namespace = repository_referent_namespace(&rref, &base_ns).map(str::to_string);
            Ok(Some(kopiur_api::common::RepositoryRef {
                namespace,
                ..rref
            }))
        }
        RepoRefLookup::SnapshotRowMissing
        | RepoRefLookup::ReferentMissing { .. }
        | RepoRefLookup::NotDerivable => Ok(None),
    }
}

/// Map a resolved repository backend to the mover connect spec for a restore.
pub(super) fn restore_connect(repo: &ResolvedRepository) -> Result<RepositoryConnect> {
    crate::snapshot::repository_connect_pub(repo)
}

/// A filesystem repository's volume, as the restore mover mounts it (`None` for an
/// object store, which mounts nothing). Pure.
///
/// Its `readOnly` comes from `operation`'s [`kopiur_mover::workspec::Operation::repository_access`] — the
/// SAME value the mover picks its kopia connect mode from, for the operation this
/// Job actually runs (a full `restore` or a `partialRestore`) — so the mount and
/// the connect cannot drift apart. They did once: a read-only mount under a
/// read-write connect, which fails every read as soon as kopia auto-compacts the
/// repository's manifests on load (the `E2E (populator-fanout)` flake; see
/// [`kopiur_mover::workspec::RepositoryAccess`]).
pub(super) fn restore_repo_volume(
    operation: &kopiur_mover::workspec::Operation,
    backend: &kopiur_api::backend::Backend,
) -> Option<VolumeMountSpec> {
    io::filesystem_repo_volume(backend, operation.repository_access())
}
