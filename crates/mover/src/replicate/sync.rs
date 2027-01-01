//! The thin kube executors: reconcile the dest-side copy `Snapshot` CRs and
//! execute the pruning mode, with bounded concurrency and 404/409 tolerance so
//! a retried Job converges instead of wedging.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_api::consts::{
    ORIGIN_LABEL, PRUNED_BY_ANNOTATION, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL,
    SNAPSHOT_REPLICATION_LABEL,
};
use kopiur_api::snapshot::{Origin, PrunedBy, Snapshot, SnapshotStatus};
use kopiur_kopia::SnapshotListEntry;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use tracing::{info, warn};

use crate::workspec::{PruningSpec, ReplicationRepositoryRef, ReplicationSourceRef};

use super::damage::damage_to_record;
use super::{
    COPY_SYNC_CONCURRENCY, CopyCorrespondence, CopyRow, CopyRows, FIELD_MANAGER, LostCopies,
    SnapKey, all_present, build_copy_snapshot, mirror_prune_names, owned_copy_rows,
    retention_prune_names, split_stale,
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
fn tolerable(err: &kube::Error) -> bool {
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

/// What [`prune_copy_crs`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneOutcome {
    /// Copies the pruning mode deleted.
    pub pruned: usize,
    /// CRs removed because their snapshot no longer exists (see
    /// [`split_stale`]).
    pub stale_removed: usize,
    /// Deletes that failed; the next run retries them.
    pub failed: usize,
    /// The copies still there, without the stale ones: what the pruning mode keeps, and
    /// what it could not delete.
    pub kept_rows: Vec<CopyRow>,
    /// The copies it deleted.
    pub deleted_rows: Vec<CopyRow>,
}

/// Remove stale copy CRs, then execute the carried pruning mode.
///
/// Both work on the copy CRs whose labels carry ALL
/// THREE of: this replication instance, `origin: replicated`, and the
/// destination repo uid, AND which record this replication's full name
/// ([`super::copy_owned_by`]: the instance label is bounded, so two
/// replications can share it). Together they make any other row unreachable
/// to this prune.
///
/// **Stale rows** (snapshot not in `dest_listing`, see [`split_stale`]) go
/// first, whatever the mode, and only the rest is counted by it. They are stamped `pruned-by:
/// replication-missing-copy`, which releases the CR without contacting the
/// repository. That stamp matters: a plain delete would run the finalizer's
/// stale-id self-heal, which finds the re-copied snapshot by identity and start
/// time and deletes it.
///
/// `pruning: retention` stamps `pruned-by: replication-retention` BEFORE each
/// delete (operator prune ⇒ breaker-exempt); `pruning: mirrorSource`
/// deliberately stamps NOTHING, so the deletes classify EXTERNAL and the dest
/// repository's mass-deletion breaker holds a bulk source-vanish.
pub async fn prune_copy_crs(
    api: &kube::Api<Snapshot>,
    repl_name: &str,
    dest_repo_uid: &str,
    pruning: &PruningSpec,
    source_keys: &BTreeSet<SnapKey>,
    dest_listing: &[SnapshotListEntry],
    lost: LostCopies,
) -> Result<PruneOutcome, kube::Error> {
    let rows = list_copy_rows(api, repl_name, dest_repo_uid).await?;
    // Only a row with an unknown id needs to know what the other CRs of this
    // repository own, so the steady state does without the bigger LIST.
    let owned = if all_present(&rows, dest_listing) {
        BTreeSet::new()
    } else {
        owned_ids(api, dest_repo_uid).await?
    };
    let rows = split_stale(rows, dest_listing, &owned);
    let stale: Vec<String> = match lost {
        LostCopies::Remove => {
            warn_stale(&rows);
            rows.stale.iter().map(|r| r.name.clone()).collect()
        }
        LostCopies::Keep => Vec::new(),
    };
    let (stale_removed, stale_failed) = prune_each(api, &stale, Some(PrunedBy::MissingCopy)).await;

    let (names, stamp) = match pruning {
        PruningSpec::None(_) => (Vec::new(), None),
        PruningSpec::Retention(r) => (
            retention_prune_names(&rows.live, &r.to_retention()),
            Some(PrunedBy::ReplicationRetention),
        ),
        PruningSpec::MirrorSource(_) => (mirror_prune_names(&rows.live, source_keys), None),
    };
    let (pruned, prune_failed) = prune_each(api, &names, stamp).await;
    // Both prune selections return the names sorted.
    let (deleted_rows, kept_rows) = rows
        .live
        .into_iter()
        .partition(|r| names.binary_search(&r.name).is_ok() && !prune_failed.contains(&r.name));
    Ok(PruneOutcome {
        pruned,
        stale_removed,
        failed: stale_failed.len() + prune_failed.len(),
        kept_rows,
        deleted_rows,
    })
}

/// Every manifest id a non-`discovered` `Snapshot` CR records for this
/// repository, whichever replication or policy it belongs to.
async fn owned_ids(
    api: &kube::Api<Snapshot>,
    dest_repo_uid: &str,
) -> Result<BTreeSet<String>, kube::Error> {
    let lp = ListParams::default().labels(&format!("{REPOSITORY_UID_LABEL}={dest_repo_uid}"));
    Ok(rows_by_manifest(&api.list(&lp).await?.items)
        .into_iter()
        .filter(|(_, rows)| {
            // A CR without a recorded snapshot owns nothing yet, label or not.
            rows.iter()
                .any(|r| r.has_snapshot && !matches!(r.origin, Some(Origin::Discovered)))
        })
        .map(|(id, _)| id)
        .collect())
}

/// Say which copies were lost: something other than Kopiur deleted them.
fn warn_stale(rows: &CopyRows) {
    let sample = |rows: &[CopyRow]| {
        rows.iter()
            .take(10)
            .map(|r| format!("{} (id {})", r.name, r.snapshot_id))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !rows.stale.is_empty() {
        warn!(
            count = rows.stale.len(),
            sample = %sample(&rows.stale),
            "removing copy Snapshots whose kopia snapshot no longer exists in the destination; \
             something other than Kopiur deleted it"
        );
    }
    if !rows.stale_pinned.is_empty() {
        warn!(
            count = rows.stale_pinned.len(),
            sample = %sample(&rows.stale_pinned),
            "pinned copy Snapshots point to a kopia snapshot that no longer exists in the \
             destination. Fix: delete them if you no longer need the record"
        );
    }
}

/// Delete each named CR, continuing past failures. Returns how many it deleted, and the
/// names it could not delete.
async fn prune_each(
    api: &kube::Api<Snapshot>,
    names: &[String],
    stamp: Option<PrunedBy>,
) -> (usize, BTreeSet<String>) {
    let mut deleted = 0usize;
    let mut failed = BTreeSet::new();
    for name in names {
        match prune_one(api, name, stamp).await {
            Ok(()) => deleted += 1,
            Err(e) => {
                warn!(snapshot = %name, error = %e, "copy CR prune failed; continuing");
                failed.insert(name.clone());
            }
        }
    }
    (deleted, failed)
}

/// The three-label selector for one replication's copies in one destination
/// repository. **Pure.** The replication label is
/// [`kopiur_api::naming::label_value`] of the CR name — what
/// [`super::copy::build_copy_snapshot`] stamps (#887). It is a CANDIDATE set
/// only: a second replication can stamp the same bounded value, so
/// [`list_copy_rows`] narrows it to the rows this replication owns.
pub(super) fn copy_rows_selector(repl_name: &str, dest_repo_uid: &str) -> String {
    format!(
        "{SNAPSHOT_REPLICATION_LABEL}={},{ORIGIN_LABEL}={},{REPOSITORY_UID_LABEL}={dest_repo_uid}",
        kopiur_api::naming::label_value(repl_name),
        Origin::Replicated.label_value(),
    )
}

/// LIST the three-label candidate set and extract the prune-relevant rows of
/// the copies this replication owns ([`owned_copy_rows`]).
///
/// Rows already being deleted are left out. Their snapshot may be gone while the
/// finalizer is still there, which would read as a copy lost to someone else,
/// and one that is on its way out should not hold a retention slot.
pub(super) async fn list_copy_rows(
    api: &kube::Api<Snapshot>,
    repl_name: &str,
    dest_repo_uid: &str,
) -> Result<Vec<CopyRow>, kube::Error> {
    let selector = copy_rows_selector(repl_name, dest_repo_uid);
    let mut list = api.list(&ListParams::default().labels(&selector)).await?;
    list.items
        .retain(|s| s.metadata.deletion_timestamp.is_none());
    Ok(owned_copy_rows(&list.items, repl_name))
}

/// Delete one pruned copy CR, annotating `pruned-by` first when there is a
/// `stamp`. The stamp is what classifies the deletion as an operator prune
/// (breaker-exempt); mirror-source deletes skip it ON PURPOSE. 404-tolerant on
/// both steps.
async fn prune_one(
    api: &kube::Api<Snapshot>,
    name: &str,
    stamp: Option<PrunedBy>,
) -> Result<(), kube::Error> {
    if let Some(stamp) = stamp {
        let body = serde_json::json!({
            "metadata": { "annotations": {
                PRUNED_BY_ANNOTATION: stamp.annotation_value(),
            } }
        });
        match api
            .patch(name, &PatchParams::default(), &Patch::Merge(&body))
            .await
        {
            Ok(_) => {}
            Err(e) if tolerable(&e) => return Ok(()), // already gone
            Err(e) => return Err(e),
        }
    }
    match api.delete(name, &DeleteParams::default()).await {
        Ok(_) => Ok(()),
        Err(e) if tolerable(&e) => Ok(()),
        Err(e) => Err(e),
    }
}
