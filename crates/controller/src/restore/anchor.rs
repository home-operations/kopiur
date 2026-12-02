//! The stable identity anchor a concrete-id restore Job carries, so the mover
//! can self-heal a STALE pinned snapshot id.
//!
//! kopia rewrites a snapshot's manifest id on pin, so a restore whose pinned id
//! predates the re-stamp fix points at a deleted manifest. The anchor (source
//! path + start time, plus username/hostname when known) survives the rewrite;
//! identity additionally guards against re-resolving to a DIFFERENT source's
//! snapshot at the same path (the same PVC subpath repeats across namespaces,
//! and, in a shared repository, across clusters).
//!
//! The START TIME is load-bearing: since MOV-1 the mover only heals a stale id
//! when the anchor carries a parseable start time, so an anchor without one
//! silently disables the heal. It therefore comes from the `Snapshot` CR the
//! controller resolved — never left `None` merely because the source was
//! `fromPolicy`/`identity` rather than `snapshotRef`.

use kube::Api;

use kopiur_api::restore::ResolvedRestore;
use kopiur_api::snapshot::Snapshot;
use kopiur_api::{Restore, RestoreSource};
use kopiur_mover::workspec::SnapshotAnchor;

use crate::context::Context;

/// The anchor for a restore Job dispatched with the concrete kopia snapshot
/// `snapshot_id`.
///
/// `pinned` is the resolution IN EFFECT for this dispatch — the one just
/// resolved on this pass (not yet visible on `restore.status`) or the stored
/// pin; a populator claim passes its own `status.claims.<pvc>.resolved`.
///
/// Sources, most specific first:
/// 1. The `Snapshot` CR the source names — `spec.source.snapshotRef`, else the
///    catalog row the controller resolved a `fromPolicy`/`identity` source to
///    (`pinned.snapshotRef`). Its recorded status keeps the correct
///    identity/timing even when its id went stale.
/// 2. Otherwise the pinned (else raw `IdentitySource`) identity, with the start
///    time taken from the catalog row recording `snapshot_id` (an explicit
///    `identity.snapshotID`, a mover-pinned claim, or a `snapshotRef` whose CR
///    is no longer readable but whose snapshot the catalog re-materialized).
///
/// A start time is only ever returned alongside the full identity (path +
/// username + hostname) — see [`heal_safe`]. Empty when nothing is recorded
/// yet (the mover then restores by id only).
pub(super) async fn restore_source_anchor(
    ctx: &Context,
    restore: &Restore,
    namespace: &str,
    pinned: Option<&ResolvedRestore>,
    snapshot_id: &str,
) -> SnapshotAnchor {
    let cr_ref = snapshot_cr_ref(&restore.spec.source, pinned, namespace);
    let from_cr = match cr_ref {
        Some((ns, name)) => anchor_from_named_cr(ctx, ns, name).await,
        None => None,
    };
    let mut anchor = from_cr.unwrap_or_else(|| anchor_from_identity(pinned, &restore.spec.source));
    if anchor.start_time.is_none() {
        // The catalog rows for this snapshot live where its named CR does, else
        // in the Restore's own namespace.
        let search_ns = cr_ref.map_or(namespace, |(ns, _)| ns);
        if let Some(rows) = catalog_rows(ctx, search_ns).await {
            fill_from_catalog(&mut anchor, &rows, snapshot_id);
        }
    }
    heal_safe(anchor)
}

/// The anchor the named `Snapshot` CR `ns/name` supplies, or `None` when it is
/// gone or unreadable (the caller then falls back to the pinned identity and
/// the catalog by id).
///
/// No kopia-id comparison against the dispatched snapshot id here,
/// deliberately: the pin's id and its `snapshotRef` were taken from the SAME
/// row (`ResolvedSource`), and the heal exists precisely for when that id went
/// stale — a re-stamped CR's id no longer equals the pinned one, so comparing
/// would discard the very anchor the heal needs.
async fn anchor_from_named_cr(ctx: &Context, ns: &str, name: &str) -> Option<SnapshotAnchor> {
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), ns);
    match api.get_opt(name).await {
        Ok(Some(snap)) => Some(anchor_from_snapshot_cr(&snap)),
        Ok(None) => {
            tracing::debug!(
                snapshot = %format!("{ns}/{name}"),
                "restore anchor: named Snapshot CR is gone; trying the catalog by id"
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                snapshot = %format!("{ns}/{name}"),
                error = %e,
                "restore anchor: could not read the named Snapshot CR; trying the catalog by id"
            );
            None
        }
    }
}

/// The `Snapshot` catalog rows of `search_ns`. Prefers the synced shared store
/// (no LIST); best-effort: a failed LIST yields `None`, leaving the anchor
/// without a start time (the mover then restores by id, with the stale-id heal
/// off).
async fn catalog_rows(ctx: &Context, search_ns: &str) -> Option<Vec<Snapshot>> {
    if let Some(store) = ctx.synced_snapshot_store() {
        return Some(
            store
                .state()
                .iter()
                .filter(|s| s.metadata.namespace.as_deref() == Some(search_ns))
                .map(|s| (**s).clone())
                .collect(),
        );
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), search_ns);
    match api.list(&kube::api::ListParams::default()).await {
        Ok(list) => Some(list.items),
        Err(e) => {
            tracing::warn!(
                namespace = search_ns,
                error = %e,
                "restore anchor: catalog LIST failed; the mover's stale-id heal is \
                 off for this Job (it restores by id only)"
            );
            None
        }
    }
}

/// **Pure.** The `(namespace, name)` of the `Snapshot` CR this restore's
/// snapshot is recorded on: `spec.source.snapshotRef`, else the catalog row a
/// `fromPolicy`/`identity` source was pinned to. `None` when neither names one.
pub(super) fn snapshot_cr_ref<'a>(
    source: &'a RestoreSource,
    pinned: Option<&'a ResolvedRestore>,
    namespace: &'a str,
) -> Option<(&'a str, &'a str)> {
    let from_spec = match source {
        RestoreSource::SnapshotRef(r) => {
            Some((r.namespace.as_deref().unwrap_or(namespace), r.name.as_str()))
        }
        RestoreSource::FromPolicy(_) | RestoreSource::Identity(_) => None,
    };
    from_spec.or_else(|| {
        pinned
            .and_then(|p| p.snapshot_ref.as_ref())
            .map(|r| (r.namespace.as_deref().unwrap_or(namespace), r.name.as_str()))
    })
}

/// **Pure.** The anchor a `Snapshot` CR's recorded status supplies: its
/// identity and `status.timing.startTime`.
pub(super) fn anchor_from_snapshot_cr(snap: &Snapshot) -> SnapshotAnchor {
    snap.status
        .as_ref()
        .map(anchor_from_snapshot_cr_status)
        .unwrap_or_default()
}

/// **Pure.** [`anchor_from_snapshot_cr`] over a `Snapshot`'s status.
fn anchor_from_snapshot_cr_status(st: &kopiur_api::snapshot::SnapshotStatus) -> SnapshotAnchor {
    let st = Some(st);
    let identity = st.and_then(|s| s.snapshot.as_ref()).map(|s| &s.identity);
    SnapshotAnchor {
        source_path: identity
            .and_then(|i| i.source_path.clone())
            .unwrap_or_default(),
        start_time: st
            .and_then(|s| s.timing.as_ref())
            .and_then(|t| t.start_time.clone()),
        username: identity.map(|i| i.username.clone()),
        hostname: identity.map(|i| i.hostname.clone()),
    }
}

/// **Pure.** The identity half of the anchor when no `Snapshot` CR supplied
/// one: the pinned `resolved.identity`, falling back to the raw
/// `IdentitySource` when nothing is pinned yet. No start time (see
/// [`fill_from_catalog`]).
pub(super) fn anchor_from_identity(
    pinned: Option<&ResolvedRestore>,
    source: &RestoreSource,
) -> SnapshotAnchor {
    let raw_identity = match source {
        RestoreSource::Identity(id) => Some(id),
        RestoreSource::SnapshotRef(_) | RestoreSource::FromPolicy(_) => None,
    };
    let resolved_identity = pinned.and_then(|p| p.identity.as_ref());
    let source_path = resolved_identity
        .and_then(|i| i.source_path.clone())
        .or_else(|| raw_identity.and_then(|id| id.source_path.clone()))
        .unwrap_or_default();
    let (username, hostname) = match (resolved_identity, raw_identity) {
        (Some(i), _) => (Some(i.username.clone()), Some(i.hostname.clone())),
        (None, Some(id)) => (Some(id.username.clone()), Some(id.hostname.clone())),
        (None, None) => (None, None),
    };
    SnapshotAnchor {
        source_path,
        start_time: None,
        username,
        hostname,
    }
}

/// **Pure.** The catalog row recording the kopia snapshot `snapshot_id`,
/// restricted to rows whose recorded identity agrees with every part of
/// `anchor` that is known — so a row of a DIFFERENT source can never lend its
/// start time.
pub(super) fn catalog_row<'a>(
    rows: &'a [Snapshot],
    snapshot_id: &str,
    anchor: &SnapshotAnchor,
) -> Option<&'a kopiur_api::snapshot::SnapshotStatus> {
    rows.iter().find_map(|snap| {
        let status = snap.status.as_ref()?;
        let info = status.snapshot.as_ref()?;
        let id = &info.identity;
        let agrees = info.kopia_snapshot_id == snapshot_id
            && (anchor.source_path.is_empty()
                || id.source_path.as_deref() == Some(anchor.source_path.as_str()))
            && anchor.username.as_deref().is_none_or(|u| u == id.username)
            && anchor.hostname.as_deref().is_none_or(|h| h == id.hostname);
        agrees.then_some(status)
    })
}

/// **Pure.** Fill `anchor`'s start time from the catalog row recording
/// `snapshot_id` ([`catalog_row`]). When the anchor knew nothing of the
/// identity (the "id alone decides" case), the identity — path, username,
/// hostname — is taken from that SAME row, so the start time never travels
/// without the identity it belongs to (see [`heal_safe`]).
pub(super) fn fill_from_catalog(anchor: &mut SnapshotAnchor, rows: &[Snapshot], snapshot_id: &str) {
    let Some(status) = catalog_row(rows, snapshot_id, anchor) else {
        return;
    };
    let from_row = anchor_from_snapshot_cr_status(status);
    anchor.start_time = from_row.start_time;
    if anchor.source_path.is_empty() {
        anchor.source_path = from_row.source_path;
    }
    if anchor.username.is_none() || anchor.hostname.is_none() {
        anchor.username = from_row.username;
        anchor.hostname = from_row.hostname;
    }
}

/// **Pure.** The mover heals a stale id by matching `source_path` + start
/// time, and the `(username, hostname)` identity only when BOTH are present
/// (`kopiur_mover::resolve::match_current_manifest`). A start time without
/// the full identity could therefore heal onto a DIFFERENT source that shares
/// the path and the start instant (the same PVC subpath across namespaces or
/// clusters). So a start time is only ever carried together with a non-empty
/// path AND both identity halves; otherwise it is dropped (the heal stays off,
/// the fail-safe direction — the restore runs by id exactly as before).
pub(super) fn heal_safe(mut anchor: SnapshotAnchor) -> SnapshotAnchor {
    let identity_complete =
        !anchor.source_path.is_empty() && anchor.username.is_some() && anchor.hostname.is_some();
    if !identity_complete {
        anchor.start_time = None;
    }
    anchor
}

#[cfg(test)]
mod tests;
