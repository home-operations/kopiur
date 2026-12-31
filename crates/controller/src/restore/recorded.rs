//! The recorded-identity source for `inheritSecurityContextFrom.snapshot`: the
//! `Snapshot` CR (and catalog row) whose `status.recorded` the mover replays.

use super::*;

/// Resolve the recorded-identity source for `inheritSecurityContextFrom.snapshot`,
/// BEFORE the mover security-context resolution. `None` unless this restore's mover
/// uses the `snapshot` variant (every other shape needs no Snapshot CR read).
///
/// - `source.snapshotRef` reads the referenced `Snapshot` CR directly (mirrors
///   [`anchor::restore_source_anchor`]) and hands back its `status.recorded` — possibly
///   absent, which the resolver turns into the actionable hold (or a reported
///   `Fallback` when the explicit context pins an identity).
/// - `source.fromPolicy`/`source.identity` run the CR-catalog search
///   ([`select_recorded_source`]): derive the kopia identity triple (fromPolicy:
///   re-resolved from the LIVE SnapshotPolicy exactly like source resolution;
///   identity: the user-supplied triple), LIST the Snapshot CRs where that source's
///   rows live, and pick the recorded-carrying row honoring
///   `asOf`/`offset`/`snapshotID`. This is what makes the GitOps re-bootstrap
///   declarative: apply Repository + SnapshotPolicy + Restore, and the restore
///   resolves the moment the catalog scan materializes a discovered row.
///
/// Namespace choice for the search: fromPolicy rows live in the POLICY's namespace
/// (schedules create Snapshots there, and the catalog materializes a discovered row
/// in the namespace named by the identity's hostname — the policy namespace by
/// construction); a raw `identity` source searches the Restore's own namespace (the
/// renamed-cluster escape hatch restores into the namespace being rebuilt).
///
/// Only rows of the repository this restore reads from count
/// ([`row_is_in_repository`]): a snapshot ID means nothing in another one.
///
/// Every `Err(MissingDependency)` or `Err(MissingRecordedIdentity)` from here is a permanent-shaped hold the caller
/// reports as `MissingRecordedIdentity` and requeues slowly.
/// Whether this restore's mover replays the identity RECORDED on its snapshot
/// (`inheritSecurityContextFrom: { snapshot: {} }`). Pure; shared by the meta
/// reader and by `resolve_snapshot`, which must then pin data + identity to the
/// SAME snapshot (the P1 coherence rule).
pub(super) fn snapshot_inherit_active(restore: &Restore) -> bool {
    use kopiur_api::common::InheritSecurityContextFrom;
    matches!(
        restore
            .spec
            .mover
            .as_ref()
            .and_then(|m| m.inherit_security_context_from.as_ref()),
        Some(InheritSecurityContextFrom::Snapshot(_))
    )
}

/// `pinned_id` is the concrete kopia snapshot id the CURRENT dispatch restores
/// (from the in-memory `RestoreSelection`), when there is one. For
/// `fromPolicy`/`identity` sources it is the coherence key: `resolve_snapshot`
/// pinned data + identity from one CR-catalog row, and passing the id back in
/// here selects exactly that row again — the recorded meta can never come from
/// a different (newer/other) snapshot than the one being restored, even if the
/// catalog changed between reconciles.
pub(super) async fn snapshot_recorded_source(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    pinned_id: Option<&str>,
    target: Option<&kopiur_api::snapshot::PvcTargetRef>,
) -> Result<Option<io::SnapshotRecordedSource>> {
    if !snapshot_inherit_active(restore) {
        return Ok(None);
    }
    // Exhaustive over the source: each arm must state how recorded meta is found.
    match &restore.spec.source {
        RestoreSource::SnapshotRef(r) => {
            let ns = r.namespace.as_deref().unwrap_or(namespace);
            let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
            let snap = api.get_opt(&r.name).await?.ok_or_else(|| {
                Error::MissingDependency(format!(
                    "snapshotRef Snapshot `{ns}/{}` not found; waiting for it (a catalog \
                     scan may still be creating it). Or use source.fromPolicy or \
                     source.identity to find it by identity.",
                    r.name
                ))
            })?;
            Ok(Some(io::SnapshotRecordedSource {
                snapshot: format!("{ns}/{}", r.name),
                meta: snap.status.as_ref().and_then(|s| s.recorded.clone()),
            }))
        }
        RestoreSource::FromPolicy(c) => {
            use kopiur_api::SnapshotPolicy;
            let cfg_ns = c.namespace.as_deref().unwrap_or(namespace);
            let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
            let config = cfg_api.get_opt(&c.name).await?.ok_or_else(|| {
                Error::MissingDependency(format!("SnapshotPolicy {cfg_ns}/{}", c.name))
            })?;
            let repo = resolve_restore_repository(ctx, restore, namespace).await?;
            // The per-PVC identity, not the policy's pathless one (#443): the CR
            // catalog is searched BY identity, so a pathless triple matches the
            // newest row of ANY member of a selector policy — the same
            // cross-volume hazard the restore itself has, by a different route.
            let lookup =
                from_policy_lookup(&config, cfg_ns, &repo, c.source_path.as_deref(), target)
                    .map_err(Error::MissingRecordedIdentity)?;
            // A pinned data id (the resolution pinned from this same catalog) selects
            // exactly that row; asOf/offset only apply on the un-pinned first pass.
            let row = search_recorded_source(
                ctx,
                &repo,
                cfg_ns,
                &lookup,
                c.as_of.as_deref().filter(|_| pinned_id.is_none()),
                if pinned_id.is_some() { 0 } else { c.offset },
                pinned_id,
            )
            .await?;
            Ok(Some(io::SnapshotRecordedSource {
                snapshot: format!("{cfg_ns}/{}", row.name),
                meta: Some(row.meta),
            }))
        }
        RestoreSource::Identity(id) => {
            let effective_pin = pinned_id.or(id.snapshot_id.as_deref());
            let repo = resolve_restore_repository(ctx, restore, namespace).await?;
            let lookup = identity_catalog_lookup(&repo, id, effective_pin.is_some())?;
            let row = search_recorded_source(
                ctx,
                &repo,
                namespace,
                &lookup,
                id.as_of.as_deref().filter(|_| effective_pin.is_none()),
                if effective_pin.is_some() {
                    0
                } else {
                    id.offset.unwrap_or(0)
                },
                effective_pin,
            )
            .await?;
            Ok(Some(io::SnapshotRecordedSource {
                snapshot: format!("{namespace}/{}", row.name),
                meta: Some(row.meta),
            }))
        }
    }
}

/// The rows a `source.identity` restore may inherit from. With a snapshot ID to
/// match as well (`id_is_pinned`), a missing path is no gap on any repository.
pub(super) fn identity_catalog_lookup(
    repo: &ResolvedRepository,
    id: &kopiur_api::restore::IdentitySource,
    id_is_pinned: bool,
) -> Result<RecordedLookup> {
    if id_is_pinned {
        return Ok(RecordedLookup::beside_snapshot_id(&identity_as_written(id)));
    }
    identity_source_lookup(&repo.route()?, id).map_err(Error::MissingRecordedIdentity)
}

/// The `Snapshot` CR row a `fromPolicy`/`identity` restore selected from the CR
/// catalog: the recorded identity it supplies AND the exact kopia snapshot it
/// belongs to, so identity and data are pinned to the SAME snapshot.
#[derive(Debug, Clone)]
pub(super) struct RecordedRow {
    /// The CR's name (in the searched namespace).
    pub(super) name: String,
    /// `status.snapshot.kopiaSnapshotID` — what the restore must pin as its data.
    pub(super) kopia_snapshot_id: String,
    /// `status.snapshot.identity` — pinned as the resolution's provenance/anchor.
    pub(super) identity: kopiur_api::common::ResolvedIdentity,
    /// `status.recorded` — the identity the restore mover replays.
    pub(super) meta: kopiur_api::recorded::RecordedSnapshotMeta,
}

/// Whether `row` is a snapshot in `repo`: by the repository it records
/// ([`kopiur_api::snapshot::repository_ref_for`]), else by its repository label. A
/// row with neither is not used, since its snapshot ID could belong anywhere. Pure.
pub(super) fn row_is_in_repository(repo: &ResolvedRepository, row: &Snapshot) -> bool {
    use kopiur_api::common::repo_key;
    match kopiur_api::snapshot::repository_ref_for(row) {
        Some(rref) => {
            repo_key(&rref, &row.namespace().unwrap_or_default())
                == repo_key(&repo.repository_ref(), "")
        }
        None => row
            .labels()
            .get(crate::consts::REPOSITORY_UID_LABEL)
            .is_some_and(|uid| *uid == repo.owner_ref.uid),
    }
}

/// LIST the namespace's Snapshot CRs of `repo` and run the pure [`select_recorded_source`]
/// over them; no match is the `MissingRecordedIdentity` hold (the scan may still be
/// running). Thin IO wrapper so the selection semantics stay unit-tested.
#[allow(clippy::too_many_arguments)]
pub(super) async fn search_recorded_source(
    ctx: &Context,
    repo: &ResolvedRepository,
    ns: &str,
    lookup: &RecordedLookup,
    as_of: Option<&str>,
    offset: i64,
    snapshot_id: Option<&str>,
) -> Result<RecordedRow> {
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
    let mut rows = api.list(&kube::api::ListParams::default()).await?.items;
    rows.retain(|row| row_is_in_repository(repo, row));
    // `asOf` was validated at admission with the same parser; re-parse defensively
    // (an unparseable stored value degrades to "no cutoff" rather than erroring —
    // the shared validator rejects it separately on the reconcile path).
    let cutoff = as_of
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    select_recorded_source(lookup, cutoff, offset, snapshot_id, &rows).ok_or_else(|| {
        Error::MissingDependency(format!(
            "no Snapshot with `status.recorded` matches `{}@{}:{}`{} in namespace \
             `{ns}` for {} yet; waiting (a catalog scan may still be running)",
            lookup.username(),
            lookup.hostname(),
            lookup.path().unwrap_or("*"),
            snapshot_id
                .map(|id| format!(" (kopia snapshot `{id}`)"))
                .unwrap_or_default(),
            kopiur_api::common::repo_key(&repo.repository_ref(), ""),
        ))
    })
}

/// §3.6 CR-catalog search, pure: pick the `Snapshot` CR whose recorded identity a
/// `fromPolicy`/`identity` restore should inherit.
///
/// Candidates must match `lookup` on `status.snapshot.identity`
/// ([`RecordedLookup::matches`]: username/hostname exact; a path must match
/// exactly, an absent one matches any path — the same "absent matches any" the
/// mover's own selector uses) and must carry `status.recorded` (a row without it cannot supply
/// an identity — the backfill adds it when the kopia snapshot carries the tag).
/// Discovered rows match too: identity comparison never touches `policyRef`.
///
/// Selection mirrors `kopiur_kopia::selection::{filter_as_of, pick_offset}` against
/// `status.timing`: a `snapshotID` pins the exact row by
/// `status.snapshot.kopiaSnapshotID` (admission forbids combining it with
/// `asOf`/`offset`); otherwise candidates are ordered newest-first by timing
/// (`endTime`, else `startTime`; undated rows sort last and are excluded under a
/// cutoff, since membership cannot be proven), `asOf` keeps rows at-or-before the
/// cutoff, and `offset` steps back from the newest (negative clamps to 0;
/// out-of-range yields `None`).
///
/// Coherence (the P1 review finding): the returned row carries its
/// `kopiaSnapshotID` so the caller can pin the DATA selection to the very
/// snapshot that supplied the identity. `resolve_snapshot` pins it for
/// `fromPolicy`/unpinned-`identity` sources whenever the `snapshot` inherit is
/// active — the mover never runs its own independent live-listing selection
/// there, so catalog lag or repository changes can no longer restore snapshot
/// B's data under snapshot A's recorded uid/gid/fsGroup.
pub(super) fn select_recorded_source(
    lookup: &RecordedLookup,
    as_of: Option<chrono::DateTime<chrono::Utc>>,
    offset: i64,
    snapshot_id: Option<&str>,
    rows: &[Snapshot],
) -> Option<RecordedRow> {
    // A row's selection timestamp: timing endTime, else startTime (RFC3339).
    let row_time = |snap: &Snapshot| -> Option<chrono::DateTime<chrono::Utc>> {
        let timing = snap.status.as_ref()?.timing.as_ref()?;
        let raw = timing
            .end_time
            .as_deref()
            .or(timing.start_time.as_deref())?;
        chrono::DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|t| t.with_timezone(&chrono::Utc))
    };
    let mut candidates: Vec<(&Snapshot, Option<chrono::DateTime<chrono::Utc>>)> = rows
        .iter()
        .filter(|snap| {
            let Some(status) = snap.status.as_ref() else {
                return false;
            };
            status.recorded.is_some()
                && status
                    .snapshot
                    .as_ref()
                    .is_some_and(|row| lookup.matches(&row.identity))
        })
        .map(|snap| (snap, row_time(snap)))
        .collect();

    let pick = |snap: &Snapshot| {
        let status = snap.status.as_ref()?;
        let info = status.snapshot.as_ref()?;
        Some(RecordedRow {
            name: snap.name_any(),
            kopia_snapshot_id: info.kopia_snapshot_id.clone(),
            identity: kopiur_api::common::ResolvedIdentity {
                username: info.identity.username.clone(),
                hostname: info.identity.hostname.clone(),
                source_path: info.identity.source_path.clone(),
            },
            meta: status.recorded.clone()?,
        })
    };

    if let Some(id) = snapshot_id {
        // An exact pin: `asOf`/`offset` are admission-rejected alongside it.
        return candidates
            .iter()
            .find(|(snap, _)| {
                snap.status
                    .as_ref()
                    .and_then(|s| s.snapshot.as_ref())
                    .is_some_and(|s| s.kopia_snapshot_id == id)
            })
            .and_then(|(snap, _)| pick(snap));
    }
    if let Some(cutoff) = as_of {
        // Undated rows cannot prove "at or before the cutoff" — exclude them.
        candidates.retain(|(_, t)| t.is_some_and(|t| t <= cutoff));
    }
    // Newest-first; undated rows last; name as the deterministic tie-break.
    candidates.sort_by(|(a, ta), (b, tb)| tb.cmp(ta).then_with(|| a.name_any().cmp(&b.name_any())));
    let idx = usize::try_from(offset.max(0)).ok()?;
    candidates.get(idx).and_then(|(snap, _)| pick(snap))
}
