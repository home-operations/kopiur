//! Which copy `Snapshot`s a replication's pruning pass may touch: the label
//! selects the candidates, the recorded replication name decides (#887).

use super::*;

use kopiur_api::consts::SNAPSHOT_REPLICATION_NAME_ANNOTATION;
use kopiur_api::snapshot::Snapshot;

/// A replication name too long for a label value, so its label is hashed.
fn long_name() -> String {
    "nightly-offsite-replication-of-the-production-database-cluster-to-b2".to_string()
}

/// The copy CR `repl_name` builds for one destination manifest, WITH its
/// status (the prune-relevant view needs the identity and timing).
fn copy_of(repl_name: &str, id: &str) -> Snapshot {
    let dest = ReplicationRepositoryRef {
        kind: "ClusterRepository".into(),
        name: "offsite".into(),
        namespace: None,
        uid: "dest-uid-1".into(),
        unique_id: None,
    };
    let source = ReplicationSourceRef {
        kind: "Repository".into(),
        name: "nas-primary".into(),
        namespace: Some("backups".into()),
    };
    let e = entry(
        id,
        "mydb",
        "prod",
        "/pvc/mydb",
        "2026-08-01T02:00:00Z",
        "2026-08-01T02:05:00Z",
    );
    let (mut snap, status) =
        build_copy_snapshot(repl_name, "backups", &dest, &source, &e, "src", 0);
    snap.status = Some(status);
    snap
}

/// A copy written before the name annotation existed.
fn legacy_copy_of(repl_name: &str, id: &str) -> Snapshot {
    let mut snap = copy_of(repl_name, id);
    snap.metadata.annotations = None;
    snap
}

fn names(rows: &[CopyRow]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

#[test]
fn a_copy_records_the_full_name_of_its_replication() {
    let long = long_name();
    assert!(long.len() > 63);
    let snap = copy_of(&long, "destid1");
    let annotations = snap.metadata.annotations.as_ref().expect("annotations");
    assert_eq!(annotations[SNAPSHOT_REPLICATION_NAME_ANNOTATION], long);
}

/// The reported collision: a long-named replication and a second one whose
/// name IS the first's bounded label value. Both stamp the same label, and
/// with one destination the prune LIST returns both sets. Neither may prune
/// the other's copies.
#[test]
fn a_replication_never_prunes_the_copies_of_one_sharing_its_label() {
    let long = long_name();
    let short = kopiur_api::naming::label_value(&long);
    assert_ne!(short, long);
    let theirs = copy_of(&long, "destid1");
    let ours = copy_of(&short, "destid2");
    assert_eq!(
        theirs.metadata.labels.as_ref().unwrap()[SNAPSHOT_REPLICATION_LABEL],
        ours.metadata.labels.as_ref().unwrap()[SNAPSHOT_REPLICATION_LABEL],
        "the premise: one label value, two replications"
    );
    let listed = [theirs.clone(), ours.clone()];

    let short_rows = owned_copy_rows(&listed, &short);
    assert_eq!(names(&short_rows), [copy_cr_name(&short, "destid2")]);
    let long_rows = owned_copy_rows(&listed, &long);
    assert_eq!(names(&long_rows), [copy_cr_name(&long, "destid1")]);

    // mirrorSource with an empty source would otherwise delete every listed
    // row: it must select only this replication's own.
    let doomed = mirror_prune_names(&short_rows, &BTreeSet::new());
    assert_eq!(doomed, [copy_cr_name(&short, "destid2")]);
}

#[test]
fn a_short_named_replication_still_prunes_its_own_copies() {
    let listed = [copy_of("offsite", "destid1"), copy_of("offsite", "destid2")];
    assert_eq!(owned_copy_rows(&listed, "offsite").len(), 2);
}

/// A copy from before the annotation existed carries only the label. When the
/// label is the replication's name verbatim, nothing else can have stamped it
/// for a different replication that also records no name, so it is still
/// pruned.
#[test]
fn a_legacy_copy_whose_label_is_the_name_verbatim_is_still_pruned() {
    let legacy = legacy_copy_of("offsite", "destid1");
    assert!(copy_owned_by(&legacy, "offsite"));
    assert_eq!(owned_copy_rows(&[legacy], "offsite").len(), 1);
}

/// A hashed label on a copy that records no name could belong to any
/// replication whose name bounds to it: it is left alone.
#[test]
fn a_legacy_copy_with_a_hashed_label_and_no_recorded_name_is_never_pruned() {
    let long = long_name();
    let legacy = legacy_copy_of(&long, "destid1");
    assert!(!copy_owned_by(&legacy, &long));
    assert!(owned_copy_rows(&[legacy], &long).is_empty());
}

/// A copy that records a DIFFERENT replication is not ours even when our name
/// fits a label verbatim (the short half of the collision, seen from the
/// legacy rule's side).
#[test]
fn a_recorded_name_always_wins_over_the_label() {
    let long = long_name();
    let short = kopiur_api::naming::label_value(&long);
    assert!(!copy_owned_by(&copy_of(&long, "destid1"), &short));
    assert!(copy_owned_by(&copy_of(&short, "destid1"), &short));
}
