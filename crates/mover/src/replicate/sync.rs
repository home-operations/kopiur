//! The thin kube executor that reconciles the dest-side copy `Snapshot` CRs, with
//! bounded concurrency and 404/409 tolerance so a retried Job converges instead of
//! wedging.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_api::consts::{ORIGIN_LABEL, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};
use kopiur_api::snapshot::{Origin, Snapshot, SnapshotStatus};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use tracing::{info, warn};

use crate::workspec::{ReplicationRepositoryRef, ReplicationSourceRef};

use super::damage::damage_to_record;
use super::{
    COPY_SYNC_CONCURRENCY, CopyCorrespondence, FIELD_MANAGER, SnapKey, build_copy_snapshot,
    owned_copy_rows,
};

/// Outcome counters of a copy-CR reconciliation wave.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopySyncOutcome {
    /// Correspondence entries whose copy CR now exists (created or confirmed).
    pub ensured: usize,
    /// Entries whose reconciliation failed (kube errors; retried next run).
    pub failed: usize,
    /// The correspondence set's size.
    pub total: usize,
}

/// Whether a kube error is tolerable during the reconciliation: a 404 (the
/// object is already gone) or a 409 (a concurrent writer got there first) —
/// both mean the goal state is being reached by someone, so the wave must not
/// fail on them.
pub(super) fn tolerable(err: &kube::Error) -> bool {
    matches!(err, kube::Error::Api(e) if e.code == 404 || e.code == 409)
}

/// One `Snapshot` CR, as far as "who has this manifest" is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ManifestRow {
    pub(super) name: String,
    pub(super) origin: Option<Origin>,
    /// Whether `status.snapshot` is recorded.
    pub(super) has_snapshot: bool,
    /// `spec.pin`.
    pub(super) pinned: bool,
}

/// Index Snapshot CRs by the manifest ids they claim. **Pure.** A row is found
/// under its snapshot-id label and under the id its status records: a pin
/// rewrites the manifest id and only the status follows, so going by the label
/// alone would give a pinned copy a second, unpinned CR that retention may prune
/// together with the snapshot both of them claim.
pub(super) fn rows_by_manifest(rows: &[Snapshot]) -> BTreeMap<String, Vec<ManifestRow>> {
    use kube::ResourceExt;
    let mut by_id: BTreeMap<String, Vec<ManifestRow>> = BTreeMap::new();
    for snap in rows {
        let labels = snap.labels();
        let origin = labels.get(ORIGIN_LABEL).and_then(|v| Origin::parse(v));
        let recorded = snap
            .status
            .as_ref()
            .and_then(|s| s.snapshot.as_ref())
            .map(|s| &s.kopia_snapshot_id);
        let ids: BTreeSet<&String> = labels
            .get(SNAPSHOT_ID_LABEL)
            .into_iter()
            .chain(recorded)
            .collect();
        for id in ids {
            by_id.entry(id.clone()).or_default().push(ManifestRow {
                name: snap.name_any(),
                origin,
                has_snapshot: recorded.is_some(),
                pinned: snap.spec.pin,
            });
        }
    }
    by_id
}

/// The snapshots this replication's pinned copy CRs stand for, by identity and
/// start time. **Pure.** A copy made again after the pinned one was lost has to
/// be pinned too, or the same run's retention could delete it.
fn pinned_copies(rows: &[Snapshot], repl_name: &str) -> BTreeSet<SnapKey> {
    let copies: Vec<Snapshot> = rows
        .iter()
        .filter(|s| {
            use kube::ResourceExt;
            // One the user is deleting has no protection left to pass on.
            s.spec.pin
                && s.metadata.deletion_timestamp.is_none()
                && s.labels().get(ORIGIN_LABEL).and_then(|v| Origin::parse(v))
                    == Some(Origin::Replicated)
        })
        .cloned()
        .collect();
    owned_copy_rows(&copies, repl_name)
        .into_iter()
        .filter_map(|r| Some((r.identity, r.start_time?)))
        .collect()
}

/// Reconcile the dest-side copy `Snapshot` CRs for the FULL correspondence
/// set, with bounded concurrency ([`COPY_SYNC_CONCURRENCY`]).
///
/// Per entry, in the adoption-invariant order:
/// 1. server-side APPLY the copy CR (labels at birth + spec pin; idempotent
///    resume) — skipped when a non-`discovered` CR already carries this
///    manifest id's label (already replicated, or a produced row);
/// 2. PATCH its status subresource with ONE atomic body;
/// 3. DELETE any `origin: discovered` duplicate (same repo-uid + snapshot-id
///    labels) in this namespace — replicated-first ordering, so the catalog
///    can never observe a gap.
pub async fn reconcile_copy_crs(
    api: &kube::Api<Snapshot>,
    repl_name: &str,
    namespace: &str,
    dest_repo: &ReplicationRepositoryRef,
    source_repo: &ReplicationSourceRef,
    correspondence: &[CopyCorrespondence],
) -> Result<CopySyncOutcome, kube::Error> {
    // One LIST up front: every Snapshot CR in this namespace carrying the dest
    // repo's uid label. This is what "already has a non-discovered CR" and
    // "discovered duplicate" are decided from.
    let lp = ListParams::default().labels(&format!("{REPOSITORY_UID_LABEL}={}", dest_repo.uid));
    let existing = api.list(&lp).await?.items;
    let by_id = rows_by_manifest(&existing);
    let pinned = pinned_copies(&existing, repl_name);
    let mut damage = damage_to_record(&existing, repl_name, correspondence);

    let mut join: tokio::task::JoinSet<Result<(), kube::Error>> = tokio::task::JoinSet::new();
    let mut outcome = CopySyncOutcome {
        total: correspondence.len(),
        ..Default::default()
    };
    let settle = |res: Option<Result<Result<(), kube::Error>, tokio::task::JoinError>>,
                  outcome: &mut CopySyncOutcome| {
        match res {
            Some(Ok(Ok(()))) => outcome.ensured += 1,
            Some(Ok(Err(e))) => {
                warn!(error = %e, "copy Snapshot CR reconciliation failed; continuing");
                outcome.failed += 1;
            }
            Some(Err(e)) => {
                warn!(error = %e, "copy Snapshot CR reconciliation task panicked; continuing");
                outcome.failed += 1;
            }
            None => {}
        }
    };

    for item in correspondence {
        let rows = by_id.get(&item.dest_entry.id);
        // An unparseable origin label (a NEWER operator's value) is treated as
        // non-discovered: conservatively neither replaced nor deleted.
        //
        // This replication's own CR for the id without a recorded snapshot is
        // one whose status write failed: it owns nothing until that is redone.
        let own_name = super::copy_cr_name(repl_name, &item.dest_entry.id);
        let replicated_exists = rows.is_some_and(|v| {
            v.iter().any(|r| {
                !matches!(r.origin, Some(Origin::Discovered))
                    && (r.has_snapshot || r.name != own_name)
            })
        });
        let dups: Vec<String> = rows
            .map(|v| {
                v.iter()
                    .filter(|r| matches!(r.origin, Some(Origin::Discovered)))
                    .map(|r| r.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let damage = damage.remove(&item.dest_entry.id);
        if replicated_exists && dups.is_empty() && damage.is_none() {
            outcome.ensured += 1;
            continue;
        }

        while join.len() >= COPY_SYNC_CONCURRENCY {
            let res = join.join_next().await;
            settle(res, &mut outcome);
        }
        let api = api.clone();
        let (mut snap, status) = build_copy_snapshot(
            repl_name,
            namespace,
            dest_repo,
            source_repo,
            &item.dest_entry,
            &item.source_manifest_id,
            item.unreadable,
        );
        // The user's protection is for the snapshot, not for one kopia id of it,
        // and writing a half-made CR again must not take back its pin.
        snap.spec.pin = pinned.contains(&(
            super::entry_triple(&item.dest_entry),
            item.dest_entry.start_time,
        )) || rows
            .is_some_and(|v| v.iter().any(|r| r.pinned && r.name == own_name));
        join.spawn(async move {
            sync_one(&api, replicated_exists, snap, status, &dups).await?;
            if let Some((name, unreadable)) = damage {
                record_damage(&api, &name, unreadable).await?;
            }
            Ok(())
        });
    }
    loop {
        let res = join.join_next().await;
        if res.is_none() {
            break;
        }
        settle(res, &mut outcome);
    }
    Ok(outcome)
}

/// Reconcile ONE copy CR: apply + atomic status PATCH (unless a replicated row
/// already exists), then delete any discovered duplicates. 404/409-tolerant.
async fn sync_one(
    api: &kube::Api<Snapshot>,
    replicated_exists: bool,
    snap: Snapshot,
    status: SnapshotStatus,
    dups: &[String],
) -> Result<(), kube::Error> {
    use kube::ResourceExt;
    let name = snap.name_any();
    if !replicated_exists {
        // (1) CREATE (SSA apply) with labels + the spec repository pin at
        // birth; force so a re-run after a partial failure re-takes the fields.
        let pp = PatchParams::apply(FIELD_MANAGER).force();
        api.patch(&name, &pp, &Patch::Apply(&snap)).await?;
        // (2) ONE atomic status body: phase + origin + kopiaSnapshotID +
        // resolved.repository + copiedFrom land together.
        let body = serde_json::json!({ "status": status });
        api.patch_status(&name, &PatchParams::default(), &Patch::Merge(&body))
            .await?;
        info!(snapshot = %name, "ensured replicated copy Snapshot CR");
    }
    // (3) Only after the replicated row exists: reap discovered duplicates
    // (the adoption-invariant ordering — the catalog never observes a gap).
    for dup in dups {
        match api.delete(dup, &DeleteParams::default()).await {
            Ok(_) => info!(duplicate = %dup, "deleted discovered duplicate of a replicated copy"),
            Err(e) if tolerable(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write on an existing copy CR how many entries its snapshot lacks. 404/409-tolerant.
async fn record_damage(
    api: &kube::Api<Snapshot>,
    name: &str,
    unreadable: u32,
) -> Result<(), kube::Error> {
    let body = serde_json::json!({ "status": { "copiedFrom": {
        "unreadableEntries": (unreadable > 0).then_some(unreadable),
    } } });
    match api
        .patch_status(name, &PatchParams::default(), &Patch::Merge(&body))
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if tolerable(&e) => Ok(()),
        Err(e) => Err(e),
    }
}
