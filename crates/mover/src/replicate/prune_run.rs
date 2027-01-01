//! Execute the pruning of a replication's copy CRs: remove the ones whose snapshot is
//! gone, then the ones the pruning mode picks.

use std::collections::BTreeSet;

use kopiur_api::consts::{
    ORIGIN_LABEL, PRUNED_BY_ANNOTATION, REPOSITORY_UID_LABEL, SNAPSHOT_REPLICATION_LABEL,
};
use kopiur_api::snapshot::{Origin, PrunedBy, Snapshot};
use kopiur_kopia::{KopiaError, SnapshotListEntry};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use tracing::warn;

use crate::workspec::PruningSpec;

use super::sync::{rows_by_manifest, tolerable};
use super::{
    CopyRow, CopyRows, LostCopies, SnapKey, all_present, mirror_prune_names, owned_copy_rows,
    retention_prune_names, split_stale,
};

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

/// What [`prune_copy_crs`] works on.
#[derive(Debug, Clone, Copy)]
pub struct PruneRun<'a> {
    /// The replication whose copies may be removed.
    pub repl_name: &'a str,
    /// The destination repository CR's uid.
    pub dest_repo_uid: &'a str,
    /// The pruning mode.
    pub pruning: &'a PruningSpec,
    /// Every snapshot the source has, for `mirrorSource`.
    pub source_keys: &'a BTreeSet<SnapKey>,
    /// The destination's snapshots after the migrate.
    pub dest_listing: &'a [SnapshotListEntry],
    /// What to do with a CR whose snapshot is gone.
    pub lost: LostCopies,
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
///
/// `dest_listing` is from before the CRs are read, and a pin or unpin in between gives a
/// snapshot a new id. So before a row counts as lost, `relist` lists the destination
/// once more. That comes after the CRs on purpose: whatever they record by then, or an
/// unrecorded snapshot of theirs, is in it.
pub async fn prune_copy_crs(
    api: &kube::Api<Snapshot>,
    run: &PruneRun<'_>,
    relist: impl AsyncFnOnce() -> Result<Vec<SnapshotListEntry>, KopiaError>,
) -> Result<PruneOutcome, kube::Error> {
    let mut lost = run.lost;
    let rows = list_copy_rows(api, run.repl_name, run.dest_repo_uid).await?;
    // Only a row with an unknown id needs to know what the other CRs of this
    // repository own, so the steady state does without the bigger LIST.
    let rows = if all_present(&rows, run.dest_listing) {
        split_stale(rows, run.dest_listing, &BTreeSet::new())
    } else {
        // One LIST for both, so that no CR can move to a new id between the two.
        let lp =
            ListParams::default().labels(&format!("{REPOSITORY_UID_LABEL}={}", run.dest_repo_uid));
        let all = api.list(&lp).await?.items;
        let (rows, owned) = (copy_rows_among(&all, run.repl_name), owned_ids(&all));
        match relist().await {
            Ok(now) => split_stale(rows, &now, &owned),
            Err(error) => {
                warn!(
                    %error,
                    "could not list the destination again; keeping copy Snapshots whose kopia \
                     snapshot seems to be missing"
                );
                lost = LostCopies::Keep;
                split_stale(rows, run.dest_listing, &owned)
            }
        }
    };
    let stale: Vec<String> = match lost {
        LostCopies::Remove => {
            warn_stale(&rows);
            rows.stale.iter().map(|r| r.name.clone()).collect()
        }
        LostCopies::Keep => Vec::new(),
    };
    let (stale_removed, stale_failed) = prune_each(api, &stale, Some(PrunedBy::MissingCopy)).await;

    let (names, stamp) = match run.pruning {
        PruningSpec::None(_) => (Vec::new(), None),
        PruningSpec::Retention(r) => (
            retention_prune_names(&rows.live, &r.to_retention()),
            Some(PrunedBy::ReplicationRetention),
        ),
        PruningSpec::MirrorSource(_) => (mirror_prune_names(&rows.live, run.source_keys), None),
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

/// Every manifest id that a non-`discovered` one of `rows` records, whichever replication
/// or policy it belongs to. **Pure.**
fn owned_ids(rows: &[Snapshot]) -> BTreeSet<String> {
    rows_by_manifest(rows)
        .into_iter()
        .filter(|(_, rows)| {
            // A CR without a recorded snapshot owns nothing yet, label or not.
            rows.iter()
                .any(|r| r.has_snapshot && !matches!(r.origin, Some(Origin::Discovered)))
        })
        .map(|(id, _)| id)
        .collect()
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
    let list = api.list(&ListParams::default().labels(&selector)).await?;
    Ok(copy_rows_among(&list.items, repl_name))
}

/// The rows [`list_copy_rows`] would give, from a list of any `Snapshot`s of the
/// repository. **Pure.**
fn copy_rows_among(snapshots: &[Snapshot], repl_name: &str) -> Vec<CopyRow> {
    let label = kopiur_api::naming::label_value(repl_name);
    let copies: Vec<Snapshot> = snapshots
        .iter()
        .filter(|s| {
            use kube::ResourceExt;
            s.metadata.deletion_timestamp.is_none()
                && s.labels().get(SNAPSHOT_REPLICATION_LABEL) == Some(&label)
                && s.labels().get(ORIGIN_LABEL).and_then(|v| Origin::parse(v))
                    == Some(Origin::Replicated)
        })
        .cloned()
        .collect();
    owned_copy_rows(&copies, repl_name)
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
