//! Idle-arm heals: the projected-credentials reap and the cross-namespace
//! discovered-duplicate reap for `ClusterRepository` destinations (plan A6).

use crate::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::replication_run::RunObservation;
use kopiur_api::SnapshotReplication;
use kopiur_api::common::RepositoryKind;
use kopiur_api::snapshot::{Origin, Snapshot};
use kube::api::DeleteParams;
use kube::{Api, ResourceExt};

// --- idle-arm heals ----------------------------------------------------------

/// The not-due heal pass: the ClusterRepository-destination duplicate reap and
/// the between-runs projected-credentials reap. Best-effort where safe;
/// propagates only the single-flight LIST error (the caller must not treat a
/// blind pass as settled).
pub(super) async fn idle_heal(
    ctx: &Context,
    repl: &SnapshotReplication,
    observed: RunObservation,
    namespace: &str,
    name: &str,
    dest: &ResolvedRepository,
) -> Result<()> {
    // Cross-namespace discovered duplicates exist only for a ClusterRepository
    // destination: a namespaced Repository's rows all live where the mover runs
    // (the mover already reaps those same-namespace).
    if matches!(
        repl.spec.destination_ref.kind,
        RepositoryKind::ClusterRepository
    ) {
        reap_cross_namespace_duplicates(ctx, name, &dest.owner_ref.uid).await;
    }
    // Projected credential copies are only needed while a mover Job can load
    // them via `envFrom`; reap them between runs so no live copy of either
    // repository's Secrets lingers (they are re-projected at the next spawn).
    // Gated on no active Job — reaping under an Active Job would strand a
    // retry pod in `CreateContainerConfigError` (the #103-class hazard). The
    // answer comes from this reconcile's single Job LIST: this is the idle arm,
    // so nothing has been spawned since it was taken.
    if projection_enabled(repl) && !observed.has_active {
        reap_srepl_projections(ctx, repl, namespace, name).await;
    }
    Ok(())
}

/// Whether this CR opted into credential projection.
pub(super) fn projection_enabled(repl: &SnapshotReplication) -> bool {
    repl.spec
        .credential_projection
        .as_ref()
        .is_some_and(|c| c.enabled)
}

/// Best-effort reap of both credential-projection prefixes (`-srepl-src` /
/// `-srepl-dst`). Infallible: cleanup must never fail a reconcile.
pub(super) async fn reap_srepl_projections(
    ctx: &Context,
    repl: &SnapshotReplication,
    namespace: &str,
    cr_name: &str,
) {
    use k8s_openapi::api::core::v1::Secret;
    let Some(uid) = repl.uid() else {
        return;
    };
    let secrets: Api<Secret> = Api::namespaced(ctx.client.clone(), namespace);
    let mut deleted = 0usize;
    for prefix in [
        io::CredsPrefix::snapshot_replication_src(cr_name),
        io::CredsPrefix::snapshot_replication_dst(cr_name),
    ] {
        let outcome = io::reap_projection(&secrets, &prefix, &uid, namespace, "run finished").await;
        deleted += outcome.deleted;
    }
    if deleted > 0 {
        ctx.metrics
            .inc_creds_secrets_reaped("terminal", deleted as u64);
    }
}

/// The reap-relevant view of one dest-repository catalog row (a `Snapshot` CR
/// carrying the destination repo's uid label). Pure data so the match decision
/// is unit-tested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateRow {
    /// The CR's namespace (a duplicate may live anywhere for a ClusterRepository).
    pub namespace: String,
    /// The CR name.
    pub name: String,
    /// `origin` LABEL, parsed totally ([`Origin::parse`] — unknown values are `None`).
    pub label_origin: Option<Origin>,
    /// `status.origin` — the controller-written provenance for the row itself.
    pub status_origin: Option<Origin>,
    /// The `snapshot-id` LABEL value.
    pub snapshot_id_label: Option<String>,
    /// `status.snapshot.kopiaSnapshotID` — the controller/mover-written
    /// provenance that CONFIRMS the label (labels alone are forgeable).
    pub status_snapshot_id: Option<String>,
}

/// **Pure.** The discovered duplicates to delete: a `discovered` row whose
/// snapshot-id label matches a `replicated` row's label AND that replicated
/// row's `status.snapshot.kopiaSnapshotID` CONFIRMS its label — status
/// provenance is the gate; a label anyone can stamp is not. The discovered
/// side's own status provenance must agree too (a mid-write row whose status
/// has not landed is conservatively spared). Unknown/absent origins are never
/// touched. Returns `(namespace, name)` pairs, in row order.
pub fn discovered_duplicate_names(rows: &[DuplicateRow]) -> Vec<(String, String)> {
    use std::collections::BTreeSet;
    let confirmed: BTreeSet<&str> = rows
        .iter()
        .filter(|r| {
            matches!(r.label_origin, Some(Origin::Replicated))
                && matches!(r.status_origin, Some(Origin::Replicated))
        })
        .filter_map(|r| {
            let label = r.snapshot_id_label.as_deref()?;
            (r.status_snapshot_id.as_deref() == Some(label)).then_some(label)
        })
        .collect();
    rows.iter()
        .filter(|r| {
            matches!(r.label_origin, Some(Origin::Discovered))
                && matches!(r.status_origin, Some(Origin::Discovered))
        })
        .filter(|r| {
            r.snapshot_id_label
                .as_deref()
                .is_some_and(|id| confirmed.contains(id))
        })
        .map(|r| (r.namespace.clone(), r.name.clone()))
        .collect()
}

/// Project a `Snapshot` CR into its [`DuplicateRow`].
fn duplicate_row(s: &Snapshot) -> DuplicateRow {
    let labels = s.labels();
    let status = s.status.as_ref();
    DuplicateRow {
        namespace: s.namespace().unwrap_or_default(),
        name: s.name_any(),
        label_origin: labels.get(ORIGIN_LABEL).and_then(|v| Origin::parse(v)),
        status_origin: status.and_then(|st| st.origin),
        snapshot_id_label: labels.get(SNAPSHOT_ID_LABEL).cloned(),
        status_snapshot_id: status
            .and_then(|st| st.snapshot.as_ref())
            .map(|i| i.kopia_snapshot_id.clone()),
    }
}

/// Reap discovered duplicates of confirmed replicated rows across ALL
/// namespaces (a `ClusterRepository` destination places discovered rows by
/// hostname, possibly outside the namespace the mover can delete in — plan A6).
/// Reads the shared `Snapshot` reflector, never an `Api::list` per pass, and
/// SKIPS entirely while that cache is cold (fail-safe: never delete off a
/// possibly-stale view). Deleting a discovered row never deletes kopia data
/// (discovered rows are forced `deletionPolicy: Retain`). Best-effort per row.
async fn reap_cross_namespace_duplicates(ctx: &Context, name: &str, dest_uid: &str) {
    let Some(store) = ctx.synced_snapshot_store() else {
        return;
    };
    let rows: Vec<DuplicateRow> = store
        .state()
        .iter()
        .filter(|s| s.labels().get(REPOSITORY_UID_LABEL).map(String::as_str) == Some(dest_uid))
        .map(|s| duplicate_row(s))
        .collect();
    for (ns, dup) in discovered_duplicate_names(&rows) {
        let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &ns);
        match api.delete(&dup, &DeleteParams::default()).await {
            Ok(_) => tracing::info!(
                replication = %name,
                snapshot = %format!("{ns}/{dup}"),
                "deleted cross-namespace discovered duplicate of a replicated copy"
            ),
            Err(kube::Error::Api(e)) if e.code == 404 || e.code == 409 => {}
            Err(e) => tracing::warn!(
                replication = %name,
                snapshot = %format!("{ns}/{dup}"),
                error = %e,
                "could not delete cross-namespace duplicate (will retry)"
            ),
        }
    }
}
