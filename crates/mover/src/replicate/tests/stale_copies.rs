//! Copy CRs whose snapshot is gone from the destination, and pruning after an
//! incomplete run (#935).

use super::*;
use std::sync::{Arc, Mutex};

use crate::replicate::sync::rows_by_manifest;
use crate::workspec::{NoPruningSpec, PruningSpec, ReplicationRetentionSpec};
use http::StatusCode;
use kopiur_api::consts::PRUNED_BY_ANNOTATION;
use kopiur_api::snapshot::{PrunedBy, Snapshot};

/// Row `name` recording manifest `id`, one day per `day`.
fn row(name: &str, id: &str, day: u32, pinned: bool) -> CopyRow {
    let at = ts(&format!("2026-01-{day:02}T00:00:00Z"));
    CopyRow {
        name: name.into(),
        snapshot_id: id.into(),
        identity: t("u", "h", "/data"),
        start_time: Some(at),
        end_time: Some(at),
        pinned,
        unreadable: 0,
    }
}

/// The destination holds `id`, started on `day`, for the rows' identity.
fn held(id: &str, day: u32) -> SnapshotListEntry {
    let at = format!("2026-01-{day:02}T00:00:00Z");
    entry(id, "u", "h", "/data", &at, &at)
}

fn names(rows: &[CopyRow]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

fn keep_latest(n: u32) -> Retention {
    Retention {
        keep_latest: Some(n),
        ..Default::default()
    }
}

/// The dangling CR and its re-made copy are the same snapshot by identity and
/// time, so GFS cannot tell them apart: counting both deletes a real copy.
#[test]
fn a_stale_row_never_takes_a_retention_slot_from_a_real_copy() {
    let rows = vec![
        row("lost-1", "gone-1", 3, false),
        row("lost-2", "gone-2", 3, false),
        row("recopied", "live-3", 3, false),
        row("older", "live-2", 2, false),
        row("pinned-lost", "gone-3", 1, true),
    ];
    let split = split_stale(
        rows,
        &[held("live-2", 2), held("live-3", 3)],
        &BTreeSet::new(),
    );
    assert_eq!(names(&split.stale), ["lost-1", "lost-2"]);
    assert_eq!(names(&split.stale_pinned), ["pinned-lost"]);
    assert_eq!(names(&split.live), ["recopied", "older"]);
    assert!(retention_prune_names(&split.live, &keep_latest(2)).is_empty());
}

/// kopia changed the snapshot's id (a pin does) and the row still has the old
/// one. Dropping the row would leave a snapshot nobody owns.
#[test]
fn a_row_whose_snapshot_only_changed_its_id_stays_live() {
    let split = split_stale(
        vec![row("renamed", "old-id", 3, false)],
        &[held("new-id", 3)],
        &BTreeSet::new(),
    );
    assert_eq!(names(&split.live), ["renamed"]);

    // One snapshot, two outdated rows: it belongs to one of them.
    let two = vec![
        row("a", "old-a", 3, false),
        row("b", "old-b", 3, false),
        row("other-day", "old-c", 4, false),
    ];
    let split = split_stale(two, &[held("new-id", 3)], &BTreeSet::new());
    assert_eq!(names(&split.live), ["a"]);
    assert_eq!(names(&split.stale), ["b", "other-day"]);
}

/// Another replication into the same repository already copied it again.
#[test]
fn a_snapshot_another_cr_owns_does_not_keep_a_row_alive() {
    let split = split_stale(
        vec![row("mine", "gone", 3, false)],
        &[held("theirs", 3)],
        &BTreeSet::from(["theirs".to_string()]),
    );
    assert_eq!(names(&split.stale), ["mine"]);
}

/// Why pruning may run although some copies did not arrive: what retention
/// deletes from any subset, it also deletes from the full set.
#[test]
fn pruning_a_partial_set_never_deletes_more_than_pruning_the_full_one() {
    let full: Vec<CopyRow> = [1, 2, 3, 5, 8, 9, 15, 16, 28, 29]
        .into_iter()
        .map(|d| row(&format!("d{d}"), "x", d, false))
        .collect();
    let policies = [
        keep_latest(3),
        Retention {
            keep_daily: Some(4),
            ..Default::default()
        },
        Retention {
            keep_latest: Some(1),
            keep_weekly: Some(3),
            keep_monthly: Some(1),
            ..Default::default()
        },
    ];
    for policy in policies {
        let all: BTreeSet<String> = retention_prune_names(&full, &policy).into_iter().collect();
        assert!(!all.is_empty());
        for mask in 0u32..(1 << full.len()) {
            let subset: Vec<CopyRow> = full
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, r)| r.clone())
                .collect();
            for name in retention_prune_names(&subset, &policy) {
                assert!(all.contains(&name), "{name} under {policy:?}, set {mask:b}");
            }
        }
    }
}

fn copy_cr(name: &str, label_id: &str, status_id: &str, day: u32) -> Snapshot {
    let time = format!("2026-01-{day:02}T00:00:00Z");
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": name,
            "namespace": "ns",
            "labels": {
                (ORIGIN_LABEL): "replicated",
                (SNAPSHOT_ID_LABEL): label_id,
                (REPOSITORY_UID_LABEL): "dest-uid",
                (SNAPSHOT_REPLICATION_LABEL): "repl",
            },
        },
        "spec": { "deletionPolicy": "Delete" },
        "status": {
            "snapshot": {
                "kopiaSnapshotID": status_id,
                "identity": { "username": "u", "hostname": "h", "sourcePath": "/data" },
            },
            "timing": { "startTime": time, "endTime": time },
        },
    }))
    .expect("copy CR fixture")
}

/// A pin rewrites the id in status only. Looking by label alone would create a
/// second CR for the pinned snapshot.
#[test]
fn a_repinned_copy_is_found_under_its_new_id() {
    let index = rows_by_manifest(&[
        copy_cr("pinned", "old", "new", 1),
        copy_cr("b", "x", "x", 2),
    ]);
    for id in ["old", "new"] {
        assert_eq!(index[id].len(), 1, "{id}");
        assert_eq!(index[id][0].name, "pinned", "{id}");
    }
    assert_eq!(index["x"].len(), 1, "one entry, not one per source");
}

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
    let outcome = prune_copy_crs(
        &api,
        "repl",
        "dest-uid",
        &pruning,
        &BTreeSet::new(),
        &[held("live-1", 1), held("live-3", 3)],
        lost,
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
    let outcome = prune_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        "repl",
        "dest-uid",
        &PruningSpec::None(NoPruningSpec {}),
        &BTreeSet::new(),
        &[held("live-3", 3)],
        LostCopies::Remove,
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

/// Reconcile one copy, manifest `k1` of day 1, against `existing`. Returns the
/// bodies of the writes to `Snapshot`s.
async fn reconcile_one(existing: Vec<Snapshot>) -> Vec<serde_json::Value> {
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": existing,
    });
    let writes = Arc::new(Mutex::new(Vec::new()));
    let log = writes.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| match req.method.as_str() {
        "GET" => (StatusCode::OK, list.clone()),
        _ => {
            log.lock().unwrap().push(req.body.clone());
            let any = copy_cr("any", "x", "x", 1);
            (StatusCode::OK, serde_json::to_value(any).unwrap())
        }
    });
    let outcome = reconcile_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        "repl",
        "ns",
        &ReplicationRepositoryRef {
            kind: "Repository".into(),
            name: "dst".into(),
            namespace: None,
            uid: "dest-uid".into(),
            unique_id: None,
        },
        &ReplicationSourceRef {
            kind: "Repository".into(),
            name: "src".into(),
            namespace: None,
        },
        &[CopyCorrespondence {
            dest_entry: held("k1", 1),
            source_manifest_id: "s1".into(),
            unreadable: 0,
        }],
    )
    .await
    .expect("reconcile");
    assert_eq!((outcome.ensured, outcome.failed), (1, 0));
    std::mem::take(&mut *writes.lock().unwrap())
}

/// The CR was applied but its status write never landed. It has the label, so it
/// used to count as done forever, owning nothing and invisible to retention.
#[tokio::test]
async fn a_copy_without_a_status_is_written_again() {
    let done = copy_cr(&copy_cr_name("repl", "k1"), "k1", "k1", 1);
    let mut half = done.clone();
    half.status = None;
    assert!(reconcile_one(vec![done]).await.is_empty());
    let writes = reconcile_one(vec![half]).await;
    assert_eq!(writes.len(), 2, "the CR and its status: {writes:?}");
    assert_eq!(writes[1]["status"]["snapshot"]["kopiaSnapshotID"], "k1");

    let mut pinned = copy_cr(&copy_cr_name("repl", "k1"), "k1", "k1", 1);
    pinned.status = None;
    pinned.spec.pin = true;
    let writes = reconcile_one(vec![pinned]).await;
    assert_eq!(writes[0]["spec"]["pin"], true, "the user's pin stays");
}

/// A pinned copy was lost and made again. The pin protects the snapshot, so the
/// new CR has to have it, or retention may delete the new copy at once.
#[tokio::test]
async fn a_copy_made_again_inherits_the_pin() {
    let pin_of = |day, pin| async move {
        let mut old = copy_cr("old", "gone", "gone", day);
        old.spec.pin = pin;
        let writes = reconcile_one(vec![old]).await;
        writes[0]["spec"]["pin"].as_bool().unwrap_or(false)
    };
    assert!(pin_of(1, true).await);
    assert!(!pin_of(1, false).await);
    assert!(!pin_of(2, true).await, "another snapshot's pin");

    let mut leaving = copy_cr("old", "gone", "gone", 1);
    leaving.spec.pin = true;
    leaving.metadata.deletion_timestamp =
        Some(serde_json::from_value(serde_json::json!("2026-01-05T00:00:00Z")).expect("timestamp"));
    let writes = reconcile_one(vec![leaving]).await;
    assert!(
        !writes[0]["spec"]["pin"].as_bool().unwrap_or(false),
        "deleted by the user"
    );
}
