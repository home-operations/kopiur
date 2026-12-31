//! Resolving a restore's source to a concrete kopia snapshot (ADR §4.6) and
//! pinning it.

use super::*;

/// A fully-resolved restore source, ready to pin to `status.resolved` (ADR §4.6):
/// the exact kopia snapshot id plus its provenance (the `Snapshot` CR or the
/// kopia identity it was selected by).
#[derive(Debug, Clone)]
pub(super) struct ResolvedSource {
    pub(super) kopia_snapshot_id: String,
    pub(super) snapshot_ref: Option<kopiur_api::common::ObjectRef>,
    pub(super) identity: Option<kopiur_api::common::ResolvedIdentity>,
}

/// The outcome of resolving a restore source in the controller (ADR §4.6): a
/// concrete snapshot the controller can pin now (`snapshotRef` / explicit id), or
/// a selector handed to the mover Job because the backend can't be listed
/// in-process (`fromPolicy` / `identity`-without-id). Exactly one — externally
/// modeled as an enum so the reconcile core must handle both.
/// What resolving a restore's source produced — or why it could not be
/// resolved at all.
///
/// [`Self::Ambiguous`] is deliberately an OUTCOME, not an [`Error`]: the
/// `Restore` and the `SnapshotPolicy` are each perfectly valid, they just name
/// no single volume for this target (a selector policy whose sources disagree on
/// `sourcePathStrategy`/`sourcePathOverride`, or share one override — #443).
/// That is reported on the affected CLAIM's own record, so one ambiguous claim
/// does not have to fail the whole reconcile of a fanned-out populator; and
/// modelling it as a variant means every caller must decide what to do with it
/// instead of a `?` quietly turning a cross-volume hazard into a generic retry.
pub(super) enum SourceResolution {
    /// Resolved: a concrete outcome, or `None` for "no snapshot matched".
    Resolved(Option<ResolveOutcome>),
    /// No single per-PVC kopia source path could be derived. The payload is the
    /// ready-to-surface what / why / fix.
    Ambiguous(String),
}

#[derive(Debug, Clone)]
pub(super) enum ResolveOutcome {
    /// Resolved here; pin `status.resolved` and dispatch with a concrete id.
    Pinned(ResolvedSource),
    /// Deferred to the mover; dispatch with this selector and let the mover pin.
    Deferred(RestoreSelector),
}

/// The policy's OWN kopia source path, for a restore whose target is not a PVC
/// (today: `target.streamExec`).
///
/// The per-PVC derivation in [`kopiur_api::expand::restore_source_path`] answers
/// "which member of a selector policy fills THIS volume" — a question a stream
/// restore does not ask, because it fills no volume. A stream policy is
/// admission-restricted to a single `stream` source, so its effective source is
/// unambiguous and [`kopiur_api::expand::identity_source_path`] yields
/// `/stream/<fileName>` — exactly what the backup side recorded. An explicit
/// `source.fromPolicy.sourcePath` still wins, as it does on the per-PVC path.
///
/// # Why this FAILS CLOSED for a non-stream policy
///
/// It would be easy to mirror step (3) of `restore_source_path` unconditionally
/// and hand back whatever `sources[0]` produces. That is wrong, and in one
/// reachable configuration it is a data-integrity bug: `target.streamExec` with
/// `source.fromPolicy` naming a `pvcSelector` policy that carries a SHARED
/// `sourcePathOverride`. `kopia_source_path` returns that override before it ever
/// looks at a PVC, the resolved identity then matches the newest snapshot of ANY
/// matched member, and the mover pipes an arbitrary volume's bytes into the
/// user's `psql`/`mysql` stdin. That is precisely the configuration
/// `restore_source_path` step (5) refuses — step (3)'s body is only sound behind
/// step (3)'s `!has_selector` precondition.
///
/// Nothing upstream prevents the pair: `validate_restore` checks only `fileName`
/// and `workloadExec` on a `StreamExec` target, and cross-CR validation is not
/// available at admission at all. So the guard lives here, and it is a shape
/// check on the EFFECTIVE SOURCE rather than a selector check — a streamExec
/// restore of a PVC/NFS policy has no single file to read either, and answering
/// it with a volume's root path would be just as wrong.
///
/// Returns the ready-to-surface message (not an [`Error`]) for the same reason
/// [`from_policy_identity`] does: it is a DOMAIN outcome about the spec pair.
pub(super) fn policy_own_source_path(
    config: &kopiur_api::SnapshotPolicy,
    source_path_override: Option<&str>,
) -> std::result::Result<kopiur_api::expand::RestoreSourcePath, String> {
    if let Some(over) = source_path_override {
        return Ok(kopiur_api::expand::RestoreSourcePath::Override(
            over.to_string(),
        ));
    }
    // Zero-source legacy tolerance, exactly as `restore_source_path` step (3) has
    // it: admission forbids a zero-source policy, but a hand-patched object may
    // carry one, and a working restore must not become a terminal error on
    // upgrade. The pathless identity is the honest answer — there is no source to
    // be wrong about.
    if config.spec.sources.is_empty() {
        return Ok(kopiur_api::expand::RestoreSourcePath::PolicySource(None));
    }
    let eff = kopiur_api::expand::effective_source(config, None).map_err(|e| e.to_string())?;
    if eff.stream.is_none() {
        return Err(stream_restore_needs_a_stream_policy_message(
            config, eff.index,
        ));
    }
    // THE shared derivation (#451) — the same call the backup side makes.
    Ok(kopiur_api::expand::RestoreSourcePath::PolicySource(
        kopiur_api::expand::identity_source_path(config, None).map_err(|e| e.to_string())?,
    ))
}

/// The what/why/fix text for a `streamExec` restore pointed at a policy whose
/// governing source is not a `stream` source. Pure so the exact wording is
/// unit-asserted.
fn stream_restore_needs_a_stream_policy_message(
    config: &kopiur_api::SnapshotPolicy,
    index: usize,
) -> String {
    format!(
        "`streamExec` restores a single file, but SnapshotPolicy `{}` source #{index} is not a \
         `stream` source. Fix: point `source.fromPolicy` at a policy with a `stream` source, name \
         the snapshot with `source.snapshotRef`, or set `source.fromPolicy.sourcePath`.",
        config.name_any(),
    )
}

/// The kopia identity a `fromPolicy` restore of `target` must read under — the
/// #443 cross-volume fix, in one place so the resolution path and the
/// recorded-identity catalog search can never disagree.
///
/// [`kopiur_api::expand::restore_source_path`] derives the PER-PVC source path
/// (override → the plain source's own path → the selector strategy applied to
/// `target`), and [`crate::snapshot_policy::config_identity_for_path`] resolves
/// the username/hostname exactly as the BACKUP side did, with that path pinned.
/// A policy whose selector sources name no single volume for `target` yields
/// `Err(message)` — fail closed, because a pathless identity matches the newest
/// snapshot of ANY member and would fill the volume with another volume's data.
/// The error is the ready-to-surface what/why/fix text, deliberately NOT an
/// [`Error`]: it is a DOMAIN outcome (a valid `Restore` plus a valid
/// `SnapshotPolicy` that together name no single volume), reported on the
/// affected claim's own record rather than as a reconcile failure.
///
/// `target: None` is a restore that fills no volume (`target.streamExec`); it
/// routes to [`policy_own_source_path`], which fails closed the same way for a
/// policy that recorded a volume tree rather than a file.
///
/// The path is found first and mapped second, so `source.fromPolicy.sourcePath` is
/// a path as the policy names it, whatever `repo` records.
pub(super) fn from_policy_lookup(
    config: &kopiur_api::SnapshotPolicy,
    config_namespace: &str,
    repo: &ResolvedRepository,
    source_path_override: Option<&str>,
    target: Option<&kopiur_api::snapshot::PvcTargetRef>,
) -> std::result::Result<RecordedLookup, String> {
    let path = match target {
        Some(target) => {
            restore_source_path(config, source_path_override, target).map_err(|e| e.to_string())?
        }
        // No target PVC means a stream restore: it fills no volume, so there is
        // nothing to derive a per-PVC path from. The identity is the policy's OWN
        // path (`/stream/<fileName>` for a stream source), with an explicit
        // `sourcePath` override honoured exactly as `restore_source_path` does.
        None => policy_own_source_path(config, source_path_override)?,
    };
    crate::snapshot_policy::recorded_lookup_for_path(config, config_namespace, repo, path.path())
        .map_err(|e| e.to_string())
}

/// What a raw `source.identity` restore looks for: the recorded name it spells
/// out, exactly as `kopia snapshot list` shows it, so nothing is mapped.
///
/// Without a `sourcePath` any path matches, unless `route` records every policy
/// under that one name: then the newest snapshot could be any policy's, and this
/// is the ready-to-surface refusal. An empty `sourcePath` is not an absent one and
/// matches nothing. Pure.
pub(super) fn identity_source_lookup(
    route: &kopiur_api::repository::RepositoryRoute,
    id: &kopiur_api::restore::IdentitySource,
) -> std::result::Result<RecordedLookup, String> {
    RecordedLookup::as_written(route, &identity_as_written(id)).map_err(|e| e.to_string())
}

/// [`identity_source_lookup`], reading the repository only when the answer depends
/// on it.
pub(super) async fn resolve_identity_source(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    id: &kopiur_api::restore::IdentitySource,
) -> Result<std::result::Result<RecordedLookup, String>> {
    if let Some(recorded) = RecordedIdentity::already_recorded(&identity_as_written(id)) {
        return Ok(Ok(recorded.into()));
    }
    let repo = resolve_restore_repository(ctx, restore, namespace).await?;
    Ok(identity_source_lookup(&repo.route()?, id))
}

/// The identity a `source.identity` spells out.
pub(super) fn identity_as_written(
    id: &kopiur_api::restore::IdentitySource,
) -> kopiur_api::common::ResolvedIdentity {
    kopiur_api::common::ResolvedIdentity {
        username: id.username.clone(),
        hostname: id.hostname.clone(),
        source_path: id.source_path.clone(),
    }
}

/// The mover's selector for `lookup`.
fn restore_selector(
    lookup: &RecordedLookup,
    as_of: Option<&str>,
    offset: i64,
    on_missing: OnMissingSnapshot,
    wait_deadline: Option<String>,
) -> RestoreSelector {
    RestoreSelector {
        username: lookup.username().to_string(),
        hostname: lookup.hostname().to_string(),
        source_path: lookup.path().map(str::to_string),
        as_of: as_of.map(str::to_string),
        offset,
        on_missing,
        wait_deadline,
    }
}

/// Resolve the restore's source (ADR §4.6). `snapshotRef`/`identity.snapshotID`
/// resolve to a concrete id the controller pins ([`ResolveOutcome::Pinned`]);
/// `fromPolicy`/`identity`-without-id defer the by-identity snapshot listing to
/// the mover Job ([`ResolveOutcome::Deferred`]) because in-process listing only
/// works for filesystem repos, and the mover reaches every backend — EXCEPT when
/// `inheritSecurityContextFrom: { snapshot: {} }` is active: the mover then
/// replays a snapshot's recorded identity, so data and identity must pin from the
/// SAME CR-catalog row ([`pin_from_recorded_catalog`]; the P1 coherence rule) and
/// those sources pin too. Returns `None` ONLY for a `snapshotRef` whose
/// `Snapshot` CR has no resolved snapshot yet (the caller applies `waitTimeout` +
/// `onMissingSnapshot`); deferred sources never return `None` — the mover applies
/// `onMissingSnapshot` in-Job.
pub(super) async fn resolve_snapshot(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    wait_anchor: i64,
    target: Option<&kopiur_api::snapshot::PvcTargetRef>,
    cache: &mut PassCache,
) -> Result<SourceResolution> {
    use kopiur_api::common::ObjectRef;
    // Selector policy is the same for both deferred arms: the per-mode default
    // onMissing unless the spec overrides it, and the waitTimeout window as an
    // ABSOLUTE deadline anchored at `wait_anchor` — the instant the window OPENED
    // (`ensure_wait_anchor`), so the in-Job wait matches the snapshotRef path and is
    // stable across pod retries — polled by the mover until that wall-clock instant.
    let on_missing = effective_on_missing(
        restore
            .spec
            .policy
            .as_ref()
            .and_then(|p| p.on_missing_snapshot),
        &restore.spec.source,
    );
    let wait_deadline = wait_deadline_rfc3339(
        wait_anchor,
        restore
            .spec
            .policy
            .as_ref()
            .and_then(|p| p.wait_timeout.as_deref()),
    );
    match &restore.spec.source {
        RestoreSource::SnapshotRef(r) => {
            let ns = r.namespace.as_deref().unwrap_or(namespace);
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
            let backup = api.get_opt(&r.name).await?;
            Ok(SourceResolution::Resolved(
                backup
                    .and_then(|b| b.status)
                    .and_then(|s| s.snapshot)
                    .map(|s| {
                        ResolveOutcome::Pinned(ResolvedSource {
                            kopia_snapshot_id: s.kopia_snapshot_id,
                            snapshot_ref: Some(ObjectRef {
                                name: r.name.clone(),
                                namespace: Some(ns.to_string()),
                            }),
                            // Record the referenced snapshot's identity (provenance, and
                            // the source-path anchor used to self-heal a stale id).
                            identity: Some(s.identity),
                        })
                    }),
            ))
        }
        RestoreSource::Identity(id) => {
            // An explicit snapshot id wins — pin it directly. Otherwise defer the
            // listing to the mover (works on every backend).
            if let Some(sid) = &id.snapshot_id {
                return Ok(SourceResolution::Resolved(Some(ResolveOutcome::Pinned(
                    ResolvedSource {
                        kopia_snapshot_id: sid.clone(),
                        snapshot_ref: None,
                        identity: Some(identity_as_written(id)),
                    },
                ))));
            }
            let lookup = match resolve_identity_source(ctx, restore, namespace, id).await? {
                Ok(lookup) => lookup,
                Err(message) => return Ok(SourceResolution::Ambiguous(message)),
            };
            if snapshot_inherit_active(restore) {
                let repo = resolve_restore_repository(ctx, restore, namespace).await?;
                // COHERENCE (the P1 review finding): the mover replays the identity
                // recorded on a snapshot, so the DATA must be that same snapshot. A
                // deferred selection would let the mover pick from the LIVE listing
                // while the identity came from the CR catalog — catalog lag or
                // repository changes could then restore snapshot B's data under
                // snapshot A's uid/gid/fsGroup. Pin both from one CR-catalog row.
                return pin_from_recorded_catalog(
                    ctx,
                    restore,
                    &repo,
                    namespace,
                    namespace,
                    &lookup,
                    id.as_of.as_deref(),
                    id.offset.unwrap_or(0),
                )
                .await
                .map(|o| SourceResolution::Resolved(Some(o)));
            }
            Ok(SourceResolution::Resolved(Some(ResolveOutcome::Deferred(
                restore_selector(
                    &lookup,
                    id.as_of.as_deref(),
                    id.offset.unwrap_or(0),
                    on_missing,
                    wait_deadline,
                ),
            ))))
        }
        RestoreSource::FromPolicy(c) => {
            // Resolve the identity from the SnapshotPolicy, then defer the listing.
            // The referents come from the PASS cache: every claim of a fanned-out
            // populator derives its path from the SAME policy, so N claims must not
            // mean N SnapshotPolicy GETs plus N repository resolutions per requeue.
            let referents = cache.policy_referents(ctx, restore, namespace, c).await?;
            let cfg_ns = referents.namespace.as_str();
            // The PER-PVC identity (#443). A selector policy resolves no path at
            // all through `config_identity`, and `RestoreSelector.source_path:
            // None` becomes the kopia filter `user@host:` — an EMPTY path that
            // matches every member, so one volume could be filled with another's
            // data. Fails closed when the policy names no single volume.
            let lookup = match from_policy_lookup(
                &referents.config,
                cfg_ns,
                &referents.repo,
                c.source_path.as_deref(),
                target,
            ) {
                Ok(lookup) => lookup,
                Err(message) => return Ok(SourceResolution::Ambiguous(message)),
            };
            if snapshot_inherit_active(restore) {
                // Same coherence rule as the `identity` arm above: identity and data
                // pin from ONE CR-catalog row, never two independent selections.
                return pin_from_recorded_catalog(
                    ctx,
                    restore,
                    &referents.repo,
                    namespace,
                    cfg_ns,
                    &lookup,
                    c.as_of.as_deref(),
                    c.offset,
                )
                .await
                .map(|o| SourceResolution::Resolved(Some(o)));
            }
            Ok(SourceResolution::Resolved(Some(ResolveOutcome::Deferred(
                restore_selector(
                    &lookup,
                    c.as_of.as_deref(),
                    c.offset,
                    on_missing,
                    wait_deadline,
                ),
            ))))
        }
    }
}

/// Pin a `fromPolicy`/unpinned-`identity` + `snapshot`-inherit restore from ONE
/// CR-catalog row: the row supplies BOTH the kopia snapshot id (the data) and,
/// later via [`snapshot_recorded_source`] re-selecting the same id, the recorded
/// identity — so the two can never diverge (the P1 coherence rule). Under catalog
/// lag this restores the newest *catalogued* snapshot rather than the newest live
/// one, coherently; the scan converges the catalog. No matching row is the
/// `MissingRecordedIdentity` hold (condition + Event + slow structural requeue).
#[allow(clippy::too_many_arguments)]
async fn pin_from_recorded_catalog(
    ctx: &Context,
    restore: &Restore,
    repo: &ResolvedRepository,
    namespace: &str,
    search_ns: &str,
    lookup: &RecordedLookup,
    as_of: Option<&str>,
    offset: i64,
) -> Result<ResolveOutcome> {
    match search_recorded_source(ctx, repo, search_ns, lookup, as_of, offset, None).await {
        Ok(row) => Ok(ResolveOutcome::Pinned(ResolvedSource {
            kopia_snapshot_id: row.kopia_snapshot_id,
            snapshot_ref: Some(kopiur_api::common::ObjectRef {
                name: row.name,
                namespace: Some(search_ns.to_string()),
            }),
            identity: Some(row.identity),
        })),
        Err(Error::MissingDependency(msg)) => {
            let api: Api<Restore> = Api::namespaced(ctx.client.clone(), namespace);
            report_missing_recorded_identity(restore, &api, &msg, ctx).await?;
            Err(Error::MissingRecordedIdentity(msg))
        }
        Err(e) => Err(e),
    }
}
