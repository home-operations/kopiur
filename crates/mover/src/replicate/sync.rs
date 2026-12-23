//! The thin kube executors: reconcile the dest-side copy `Snapshot` CRs and
//! execute the pruning mode, with bounded concurrency and 404/409 tolerance so
//! a retried Job converges instead of wedging.

use std::collections::{BTreeMap, BTreeSet};

use kopiur_api::consts::{
    ORIGIN_LABEL, PRUNED_BY_ANNOTATION, REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL,
    SNAPSHOT_REPLICATION_LABEL,
};
use kopiur_api::snapshot::{Origin, PrunedBy, Snapshot, SnapshotStatus};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use tracing::{info, warn};

use crate::workspec::{PruningSpec, ReplicationRepositoryRef, ReplicationSourceRef};

use super::{
    COPY_SYNC_CONCURRENCY, CopyCorrespondence, CopyRow, FIELD_MANAGER, SnapKey,
    build_copy_snapshot, mirror_prune_names, owned_copy_rows, retention_prune_names,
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
    // repo's uid label, keyed by its snapshot-id label. This is what "already
    // has a non-discovered CR" and "discovered duplicate" are decided from.
    let lp = ListParams::default().labels(&format!("{REPOSITORY_UID_LABEL}={}", dest_repo.uid));
    let existing = api.list(&lp).await?;
    let mut by_id: BTreeMap<String, Vec<(String, Option<Origin>)>> = BTreeMap::new();
    for snap in existing.items {
        use kube::ResourceExt;
        let labels = snap.labels();
        let Some(id) = labels.get(SNAPSHOT_ID_LABEL) else {
            continue;
        };
        let origin = labels.get(ORIGIN_LABEL).and_then(|v| Origin::parse(v));
        by_id
            .entry(id.clone())
            .or_default()
            .push((snap.name_any(), origin));
    }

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
        let replicated_exists = rows.is_some_and(|v| {
            v.iter()
                .any(|(_, origin)| !matches!(origin, Some(Origin::Discovered)))
        });
        let dups: Vec<String> = rows
            .map(|v| {
                v.iter()
                    .filter(|(_, o)| matches!(o, Some(Origin::Discovered)))
                    .map(|(n, _)| n.clone())
                    .collect()
            })
            .unwrap_or_default();
        if replicated_exists && dups.is_empty() {
            outcome.ensured += 1;
            continue;
        }

        while join.len() >= COPY_SYNC_CONCURRENCY {
            let res = join.join_next().await;
            settle(res, &mut outcome);
        }
        let api = api.clone();
        let (snap, status) = build_copy_snapshot(
            repl_name,
            namespace,
            dest_repo,
            source_repo,
            &item.dest_entry,
            &item.source_manifest_id,
        );
        join.spawn(async move {
            sync_one(&api, replicated_exists, snap, status, &dups).await?;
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

/// Execute the carried pruning mode over the copy CRs whose labels carry ALL
/// THREE of: this replication instance, `origin: replicated`, and the
/// destination repo uid, AND which record this replication's full name
/// ([`super::copy_owned_by`]: the instance label is bounded, so two
/// replications can share it). Together they make any other row unreachable
/// to this prune. Returns `(pruned, failed)` counts.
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
) -> Result<(usize, usize), kube::Error> {
    let (names, stamp): (Vec<String>, bool) = match pruning {
        PruningSpec::None(_) => return Ok((0, 0)),
        PruningSpec::Retention(r) => {
            let rows = list_copy_rows(api, repl_name, dest_repo_uid).await?;
            (retention_prune_names(&rows, &r.to_retention()), true)
        }
        PruningSpec::MirrorSource(_) => {
            let rows = list_copy_rows(api, repl_name, dest_repo_uid).await?;
            (mirror_prune_names(&rows, source_keys), false)
        }
    };
    let mut pruned = 0usize;
    let mut failed = 0usize;
    for name in &names {
        match prune_one(api, name, stamp).await {
            Ok(()) => pruned += 1,
            Err(e) => {
                warn!(snapshot = %name, error = %e, "copy CR prune failed; continuing");
                failed += 1;
            }
        }
    }
    Ok((pruned, failed))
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
async fn list_copy_rows(
    api: &kube::Api<Snapshot>,
    repl_name: &str,
    dest_repo_uid: &str,
) -> Result<Vec<CopyRow>, kube::Error> {
    let selector = copy_rows_selector(repl_name, dest_repo_uid);
    let list = api.list(&ListParams::default().labels(&selector)).await?;
    Ok(owned_copy_rows(&list.items, repl_name))
}

/// Delete one pruned copy CR, annotating `pruned-by: replication-retention`
/// first when `stamp` (retention mode) — the stamp is what classifies the
/// deletion as an operator prune (breaker-exempt); mirror-source deletes skip
/// it ON PURPOSE. 404-tolerant on both steps.
async fn prune_one(api: &kube::Api<Snapshot>, name: &str, stamp: bool) -> Result<(), kube::Error> {
    if stamp {
        let body = serde_json::json!({
            "metadata": { "annotations": {
                PRUNED_BY_ANNOTATION: PrunedBy::ReplicationRetention.annotation_value(),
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
