//! Executing the pruning: what is written, and what counts as lost while pins and unpins
//! change ids under the run (#935).

use super::stale_copies::{copy_cr, held};
use super::*;
use std::sync::{Arc, Mutex};

use crate::workspec::{NoPruningSpec, PruningSpec, ReplicationRetentionSpec};
use http::StatusCode;
use kopiur_api::consts::PRUNED_BY_ANNOTATION;
use kopiur_api::snapshot::{PrunedBy, Snapshot};

/// Every write `prune_copy_crs` makes, as `METHOD name stamp`.
async fn prune_writes(
    pruning: PruningSpec,
    lost: LostCopies,
    fail_deletes: bool,
) -> (PruneOutcome, Vec<String>) {
    // Kopiur's own delete of this one is half done: neither stale nor a copy.
    let mut leaving = copy_cr("leaving", "gone-too", "gone-too", 2);
    leaving.metadata.deletion_timestamp =
        Some(serde_json::from_value(serde_json::json!("2026-01-05T00:00:00Z")).expect("timestamp"));
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {},
        "items": [
            copy_cr("lost", "gone", "gone", 3),
            copy_cr("new", "live-3", "live-3", 3),
            copy_cr("old", "live-1", "live-1", 1),
            leaving,
        ],
    });
    let writes = Arc::new(Mutex::new(Vec::new()));
    let log = writes.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| {
        let name = req.path.rsplit('/').next().unwrap_or_default().to_string();
        match req.method.as_str() {
            "GET" => (StatusCode::OK, list.clone()),
            method => {
                let stamp = req.body["metadata"]["annotations"][PRUNED_BY_ANNOTATION]
                    .as_str()
                    .unwrap_or_default();
                log.lock().unwrap().push(format!("{method} {name} {stamp}"));
                if fail_deletes && method == "DELETE" {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        kopiur_testkit::status_body(500, "InternalError", "no"),
                    );
                }
                (
                    StatusCode::OK,
                    serde_json::to_value(copy_cr(&name, "x", "x", 1)).unwrap(),
                )
            }
        }
    });
    let api = kube::Api::<Snapshot>::namespaced(client, "ns");
    let listing = [held("live-1", 1), held("live-3", 3)];
    let outcome = prune_copy_crs(
        &api,
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &pruning,
            source_keys: &BTreeSet::new(),
            dest_listing: &listing,
            lost,
        },
        async || Ok(listing.to_vec()),
    )
    .await
    .expect("prune");
    let writes = writes.lock().unwrap().clone();
    (outcome, writes)
}

/// The stale CR goes under its own stamp, which keeps its finalizer out of the
/// repository; the real prune keeps the retention stamp.
#[tokio::test]
async fn stale_and_pruned_copies_carry_different_stamps() {
    let retention = PruningSpec::Retention(ReplicationRetentionSpec {
        keep_latest: Some(1),
        ..Default::default()
    });
    let (outcome, writes) = prune_writes(retention, LostCopies::Remove, false).await;
    assert_eq!(
        (outcome.pruned, outcome.stale_removed, outcome.failed),
        (1, 1, 0)
    );
    let missing = PrunedBy::MissingCopy.annotation_value();
    let retention = PrunedBy::ReplicationRetention.annotation_value();
    assert_eq!(
        writes,
        [
            format!("PATCH lost {missing}"),
            "DELETE lost ".to_string(),
            format!("PATCH old {retention}"),
            "DELETE old ".to_string(),
        ]
    );
}

/// `pruning: none` keeps every copy, but a CR without a snapshot is not one.
#[tokio::test]
async fn stale_copies_are_removed_without_a_pruning_mode() {
    let (outcome, writes) = prune_writes(
        PruningSpec::None(NoPruningSpec {}),
        LostCopies::Remove,
        false,
    )
    .await;
    assert_eq!((outcome.pruned, outcome.stale_removed), (0, 1));
    assert_eq!(writes.len(), 2, "{writes:?}");
}

#[tokio::test]
async fn failed_stale_removals_are_counted() {
    let (outcome, _) = prune_writes(
        PruningSpec::None(NoPruningSpec {}),
        LostCopies::Remove,
        true,
    )
    .await;
    assert_eq!((outcome.stale_removed, outcome.failed), (0, 1));
}

/// The new copy's CR exists but its status write failed, so it owns nothing yet.
/// Dropping the old CR for it could leave the snapshot without any owner.
#[tokio::test]
async fn a_row_is_kept_while_the_new_copy_has_no_status() {
    let mut half = copy_cr("new", "live-3", "live-3", 3);
    half.status = None;
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {},
        "items": [copy_cr("lost", "gone", "gone", 3), half],
    });
    let client = kopiur_testkit::routed_client("ns", move |req| {
        assert_eq!(req.method, "GET", "nothing is written");
        (StatusCode::OK, list.clone())
    });
    let listing = [held("live-3", 3)];
    let outcome = prune_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &PruningSpec::None(NoPruningSpec {}),
            source_keys: &BTreeSet::new(),
            dest_listing: &listing,
            lost: LostCopies::Remove,
        },
        async || Ok(listing.to_vec()),
    )
    .await
    .expect("prune");
    assert_eq!(
        (outcome.pruned, outcome.stale_removed, outcome.failed),
        (0, 0, 0)
    );
}

/// Connected to a repository nobody recorded, a missing snapshot proves nothing.
/// The row is neither removed nor given a retention slot.
#[tokio::test]
async fn nothing_is_removed_as_lost_from_an_unconfirmed_destination() {
    let retention = PruningSpec::Retention(ReplicationRetentionSpec {
        keep_latest: Some(1),
        ..Default::default()
    });
    let (outcome, writes) = prune_writes(retention, LostCopies::Keep, false).await;
    assert_eq!((outcome.pruned, outcome.stale_removed), (1, 0));
    assert!(writes.iter().all(|w| w.contains(" old ")), "{writes:?}");
}

/// Prune `rows` after a run that listed `listed`, in a destination that holds `now` by
/// the time it is asked again. Returns the outcome, and the names of the CRs written to.
async fn prune_after_change(
    rows: Vec<Snapshot>,
    listed: &[SnapshotListEntry],
    now: Result<Vec<SnapshotListEntry>, kopiur_kopia::KopiaError>,
) -> (PruneOutcome, BTreeSet<String>) {
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": rows,
    });
    let written = Arc::new(Mutex::new(BTreeSet::new()));
    let log = written.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| {
        if req.method == "GET" {
            return (StatusCode::OK, list.clone());
        }
        let name = req.path.rsplit('/').next().unwrap_or_default().to_string();
        log.lock().unwrap().insert(name);
        let any = copy_cr("any", "x", "x", 1);
        (StatusCode::OK, serde_json::to_value(any).unwrap())
    });
    let now = Mutex::new(Some(now));
    let outcome = prune_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &PruningSpec::None(NoPruningSpec {}),
            source_keys: &BTreeSet::new(),
            dest_listing: listed,
            lost: LostCopies::Remove,
        },
        async || now.lock().unwrap().take().expect("asked once"),
    )
    .await
    .expect("prune");
    let written = written.lock().unwrap().clone();
    (outcome, written)
}

/// An unpin gives the snapshot a new id and the CR follows, both after the run listed
/// the destination. In that listing the copy looks lost, and its old id looks owned,
/// because the CR keeps it in its label. Removing the CR would leave the snapshot
/// without an owner.
#[tokio::test]
async fn a_copy_unpinned_during_the_run_is_not_lost() {
    let unpinned = copy_cr("unpinned", "first-id", "new-id", 1);
    let listed = [held("first-id", 1)];
    let (outcome, written) =
        prune_after_change(vec![unpinned], &listed, Ok(vec![held("new-id", 1)])).await;
    assert_eq!((outcome.stale_removed, outcome.kept_rows.len()), (0, 1));
    assert!(written.is_empty(), "{written:?}");

    // The CR has not caught up yet.
    let behind = copy_cr("unpinned", "first-id", "pinned-id", 1);
    let listed = [held("first-id", 1)];
    let (outcome, written) =
        prune_after_change(vec![behind], &listed, Ok(vec![held("new-id", 1)])).await;
    assert_eq!((outcome.stale_removed, outcome.kept_rows.len()), (0, 1));
    assert!(written.is_empty(), "{written:?}");
}

/// The CR catches up while the run reads the CRs. Read one after the other, the copy has
/// its old id and the new one belongs to someone: the copy itself.
#[tokio::test]
async fn a_copy_that_catches_up_while_the_crs_are_read_is_not_lost() {
    let reads = Arc::new(Mutex::new(0));
    let client = kopiur_testkit::routed_client("ns", move |req| {
        assert_eq!(req.method, "GET", "nothing is written");
        let mut reads = reads.lock().unwrap();
        *reads += 1;
        let id = if *reads == 1 { "pinned-id" } else { "new-id" };
        let list = serde_json::json!({
            "apiVersion": "v1", "kind": "List", "metadata": {},
            "items": [copy_cr("unpinned", "first-id", id, 1)],
        });
        (StatusCode::OK, list)
    });
    let outcome = prune_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &PruningSpec::None(NoPruningSpec {}),
            source_keys: &BTreeSet::new(),
            dest_listing: &[held("first-id", 1)],
            lost: LostCopies::Remove,
        },
        async || Ok(vec![held("new-id", 1)]),
    )
    .await
    .expect("prune");
    assert_eq!((outcome.stale_removed, outcome.kept_rows.len()), (0, 1));
}

/// What is missing in both listings is lost. When the second one fails, nothing is known
/// for sure, and the next run looks again.
#[tokio::test]
async fn a_lost_copy_is_removed_only_when_a_second_look_agrees() {
    let rows = || {
        vec![
            copy_cr("lost", "gone", "gone", 3),
            copy_cr("b", "b", "b", 1),
        ]
    };
    let listed = [held("b", 1)];
    let (outcome, written) = prune_after_change(rows(), &listed, Ok(listed.to_vec())).await;
    assert_eq!(outcome.stale_removed, 1);
    assert_eq!(written, BTreeSet::from(["lost".to_string()]));

    let failed = kopiur_kopia::KopiaError::EmptyOutput {
        context: "snapshot list".into(),
        stderr_tail: String::new(),
    };
    let (outcome, written) = prune_after_change(rows(), &listed, Err(failed)).await;
    assert_eq!((outcome.stale_removed, outcome.failed), (0, 0));
    assert!(written.is_empty(), "{written:?}");
}
