//! Copies that lack files: found against the source, and remembered on their CR for when
//! the source no longer has the original.

use super::*;
use std::sync::{Arc, Mutex};

use crate::workspec::{NoPruningSpec, PruningSpec, ReplicationRetentionSpec};
use http::StatusCode;
use kopiur_api::snapshot::Snapshot;

/// Manifest `id` of `u@h:/data`, started on `day`, `unreadable` entries short.
fn held(id: &str, day: u32, unreadable: u64) -> SnapshotListEntry {
    let at = format!("2026-01-{day:02}T00:00:00Z");
    let mut e = entry(id, "u", "h", "/data", &at, &at);
    e.stats.error_count = unreadable;
    e
}

/// The CR of manifest `id`, as replication `repl` wrote it.
fn copy_cr(id: &str, day: u32, unreadable: Option<u32>) -> Snapshot {
    let time = format!("2026-01-{day:02}T00:00:00Z");
    let mut cr = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": format!("cr-{id}"),
            "namespace": "ns",
            "labels": {
                (ORIGIN_LABEL): "replicated",
                (SNAPSHOT_ID_LABEL): id,
                (REPOSITORY_UID_LABEL): "dest-uid",
                (SNAPSHOT_REPLICATION_LABEL): "repl",
            },
        },
        "spec": { "deletionPolicy": "Delete" },
        "status": {
            "snapshot": {
                "kopiaSnapshotID": id,
                "identity": { "username": "u", "hostname": "h", "sourcePath": "/data" },
            },
            "timing": { "startTime": time, "endTime": time },
            "copiedFrom": {
                "repository": { "name": "src" }, "sourceManifestId": "s", "startTime": time,
            },
        },
    });
    if let Some(n) = unreadable {
        cr["status"]["copiedFrom"]["unreadableEntries"] = n.into();
    }
    serde_json::from_value(cr).expect("copy CR fixture")
}

fn ids(damaged: &[DamagedCopy]) -> Vec<&str> {
    damaged.iter().map(|d| d.id.as_str()).collect()
}

/// Each write, as `(METHOD name, body)`.
type Writes = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

/// An API server that lists `rows` and logs the writes.
fn api(rows: Vec<Snapshot>) -> (kube::Api<Snapshot>, Writes) {
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": rows,
    });
    let writes = Arc::new(Mutex::new(Vec::new()));
    let log = writes.clone();
    let client = kopiur_testkit::routed_client("ns", move |req| match req.method.as_str() {
        "GET" => (StatusCode::OK, list.clone()),
        method => {
            let name = req
                .path
                .trim_end_matches("/status")
                .rsplit('/')
                .next()
                .unwrap_or_default();
            log.lock()
                .unwrap()
                .push((format!("{method} {name}"), req.body.clone()));
            let any = copy_cr("any", 1, None);
            (StatusCode::OK, serde_json::to_value(any).unwrap())
        }
    });
    (kube::Api::namespaced(client, "ns"), writes)
}

/// Reconcile the copies `dest` of `source` against the CRs `rows`, and return the writes.
async fn reconcile(
    rows: Vec<Snapshot>,
    source: &[SnapshotListEntry],
    dest: &[SnapshotListEntry],
) -> Vec<(String, serde_json::Value)> {
    let (api, writes) = api(rows);
    let selected = select_identities(&[], &[], source);
    let outcome = reconcile_copy_crs(
        &api,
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
        &correspondence_set(source, &selected, dest),
    )
    .await
    .expect("reconcile");
    assert_eq!(outcome.failed, 0);
    std::mem::take(&mut *writes.lock().unwrap())
}

/// The run that can still compare writes down what it finds: on a new CR, and on one from
/// before it was recorded.
#[tokio::test]
async fn damage_is_recorded_on_the_copys_cr() {
    let source = [held("s1", 1, 0)];
    let writes = reconcile(vec![], &source, &[held("d1", 1, 3)]).await;
    assert_eq!(
        writes[1].1["status"]["copiedFrom"]["unreadableEntries"], 3,
        "{writes:#?}"
    );

    let old = copy_cr("d1", 1, None);
    let writes = reconcile(vec![old], &source, &[held("d1", 1, 3)]).await;
    assert_eq!(writes.len(), 1, "{writes:#?}");
    assert_eq!(writes[0].0, "PATCH cr-d1");
    assert_eq!(
        writes[0].1,
        serde_json::json!({ "status": { "copiedFrom": { "unreadableEntries": 3 } } })
    );

    // Nothing to write when it is there already, or when nothing is wrong.
    let known = copy_cr("d1", 1, Some(3));
    assert!(
        reconcile(vec![known], &source, &[held("d1", 1, 3)])
            .await
            .is_empty()
    );
    let healthy = copy_cr("d1", 1, None);
    assert!(
        reconcile(vec![healthy], &source, &[held("d1", 1, 0)])
            .await
            .is_empty()
    );
}

/// Another replication's row, or a policy's own backup, is not this one's to annotate.
#[tokio::test]
async fn damage_is_recorded_on_own_copies_only() {
    let source = [held("s1", 1, 0)];
    let mut produced = copy_cr("d1", 1, None);
    let labels = produced.metadata.labels.as_mut().unwrap();
    labels.insert(ORIGIN_LABEL.into(), "manual".into());
    assert!(
        reconcile(vec![produced], &source, &[held("d1", 1, 3)])
            .await
            .is_empty()
    );

    let mut theirs = copy_cr("d1", 1, None);
    let labels = theirs.metadata.labels.as_mut().unwrap();
    labels.insert(SNAPSHOT_REPLICATION_LABEL.into(), "other".into());
    assert!(
        reconcile(vec![theirs], &source, &[held("d1", 1, 3)])
            .await
            .is_empty()
    );
}

async fn prune(
    rows: Vec<Snapshot>,
    dest: &[SnapshotListEntry],
    pruning: PruningSpec,
) -> PruneOutcome {
    let (api, _) = api(rows);
    prune_copy_crs(
        &api,
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &pruning,
            source_keys: &BTreeSet::new(),
            dest_listing: dest,
            lost: LostCopies::Remove,
        },
        async || Ok(dest.to_vec()),
    )
    .await
    .expect("prune")
}

/// The source's retention removed the original, so there is nothing to compare with. The
/// copy still lacks the files, and has to keep being counted.
#[tokio::test]
async fn damage_is_still_counted_after_the_original_is_gone() {
    let source = [held("s2", 2, 0)];
    let selected = select_identities(&[], &[], &source);
    let dest = [held("d1", 1, 3), held("d2", 2, 0)];
    let found = damaged_copies(&source, &selected, &dest);
    assert!(found.is_empty(), "the listing alone cannot tell");

    let rows = vec![copy_cr("d1", 1, Some(3)), copy_cr("d2", 2, None)];
    let pruned = prune(rows, &dest, PruningSpec::None(NoPruningSpec {})).await;
    let left = damage_left(&found, &pruned);
    assert_eq!(ids(&left), ["d1"]);
    assert_eq!(left[0].unreadable, 3);
}

/// A copy that is found and remembered counts once. One that this run pruned, or whose
/// snapshot is lost, does not count.
#[tokio::test]
async fn damage_is_counted_once_and_only_while_the_copy_exists() {
    let source = [held("s1", 1, 0), held("s2", 2, 0), held("s3", 3, 0)];
    let selected = select_identities(&[], &[], &source);
    let dest = [held("d1", 1, 3), held("d2", 2, 1), held("d3", 3, 0)];
    let found = damaged_copies(&source, &selected, &dest);
    assert_eq!(ids(&found), ["d1", "d2"]);

    let rows = || {
        vec![
            copy_cr("d1", 1, Some(3)),
            copy_cr("d2", 2, Some(1)),
            copy_cr("d3", 3, None),
            copy_cr("lost", 4, Some(9)),
        ]
    };
    let all = prune(rows(), &dest, PruningSpec::None(NoPruningSpec {})).await;
    assert_eq!(ids(&damage_left(&found, &all)), ["d1", "d2"]);

    let keep_two = PruningSpec::Retention(ReplicationRetentionSpec {
        keep_latest: Some(2),
        ..Default::default()
    });
    let pruned = prune(rows(), &dest, keep_two).await;
    assert_eq!((pruned.pruned, pruned.stale_removed), (1, 1));
    assert_eq!(ids(&damage_left(&found, &pruned)), ["d2"]);
}

/// A pin during the run gave the copy a new id, which its CR has by now. It is one copy,
/// whether it is kept or pruned.
#[test]
fn damage_is_counted_once_when_the_id_changes_during_the_run() {
    let source = [held("s1", 1, 0), held("s2", 2, 0)];
    let selected = select_identities(&[], &[], &source);
    let found = damaged_copies(
        &source,
        &selected,
        &[held("old-id", 1, 3), held("d2", 2, 1)],
    );
    assert_eq!(ids(&found), ["old-id", "d2"]);

    let rows = [copy_cr("new-id", 1, Some(3)), copy_cr("d2", 2, Some(1))];
    let rows = owned_copy_rows(&rows, "repl");
    let kept = PruneOutcome {
        kept_rows: rows.clone(),
        ..Default::default()
    };
    assert_eq!(damage_left(&found, &kept).len(), 2);

    let pruned = PruneOutcome {
        deleted_rows: rows[..1].to_vec(),
        kept_rows: rows[1..].to_vec(),
        ..Default::default()
    };
    assert_eq!(ids(&damage_left(&found, &pruned)), ["d2"]);
}

/// A delete that failed leaves the copy where it is, so it still counts.
#[tokio::test]
async fn damage_is_still_counted_when_the_delete_fails() {
    let list = serde_json::json!({
        "apiVersion": "v1", "kind": "List", "metadata": {},
        "items": [copy_cr("d1", 1, Some(3)), copy_cr("d2", 2, None)],
    });
    let client = kopiur_testkit::routed_client("ns", move |req| match req.method.as_str() {
        "GET" => (StatusCode::OK, list.clone()),
        "DELETE" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            kopiur_testkit::status_body(500, "InternalError", "no"),
        ),
        _ => {
            let any = copy_cr("any", 1, None);
            (StatusCode::OK, serde_json::to_value(any).unwrap())
        }
    });
    let dest = [held("d1", 1, 3), held("d2", 2, 0)];
    let pruned = prune_copy_crs(
        &kube::Api::<Snapshot>::namespaced(client, "ns"),
        &PruneRun {
            repl_name: "repl",
            dest_repo_uid: "dest-uid",
            pruning: &PruningSpec::Retention(ReplicationRetentionSpec {
                keep_latest: Some(1),
                ..Default::default()
            }),
            source_keys: &BTreeSet::new(),
            dest_listing: &dest,
            lost: LostCopies::Remove,
        },
        async || Ok(dest.to_vec()),
    )
    .await
    .expect("prune");
    assert_eq!((pruned.pruned, pruned.failed), (0, 1));
    assert_eq!(ids(&damage_left(&[], &pruned)), ["d1"]);
}

/// A destination seeded blob by blob holds the source's own manifests. What its backup
/// skipped is not damage, also once the source has dropped the original.
#[tokio::test]
async fn files_the_source_backup_skipped_are_never_damage() {
    let root: kopiur_kopia::RootEntry =
        serde_json::from_value(serde_json::json!({ "obj": "k1" })).unwrap();
    let mut original = held("m1", 1, 5);
    original.root_entry = Some(root);
    let writes = reconcile(vec![], &[original.clone()], &[original.clone()]).await;
    assert!(
        writes[1].1["status"]["copiedFrom"]
            .get("unreadableEntries")
            .is_none(),
        "{writes:#?}"
    );
    let pruned = prune(
        vec![copy_cr("m1", 1, None)],
        &[original],
        PruningSpec::None(NoPruningSpec {}),
    )
    .await;
    assert!(damage_left(&[], &pruned).is_empty());
}

/// Nothing in the source matches any more, so the run copies and prunes nothing. The
/// damaged copies it made before are still there.
#[tokio::test]
async fn a_run_without_a_match_still_counts_remembered_damage() {
    let (api, writes) = api(vec![
        copy_cr("d1", 1, Some(3)),
        copy_cr("d2", 2, None),
        copy_cr("lost", 4, Some(9)),
    ]);
    let damaged = remembered_damage(
        &api,
        "repl",
        "dest-uid",
        &[held("d1", 1, 3), held("d2", 2, 0)],
    )
    .await
    .expect("list");
    assert_eq!(ids(&damaged), ["d1"]);
    assert!(writes.lock().unwrap().is_empty());
}
