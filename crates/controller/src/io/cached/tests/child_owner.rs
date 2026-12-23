//! #887 final review: a name label is not injective, so the populations that
//! retention and the cascades DELETE from are checked against the owner each
//! row records, not the label alone.

use super::snapshot_enumeration::{CONFIG_LABEL, SCHEDULE_LABEL, prime_snapshot_store};
use super::*;

use kopiur_api::common::PolicyRef;

/// A policy whose 63-character name is, verbatim, what `long` hashes to.
fn colliding_names() -> (String, String) {
    let long = "p".repeat(100);
    let short = kopiur_api::naming::label_value(&long);
    assert_eq!(short.len(), 63);
    assert_eq!(
        kopiur_api::naming::label_value(&short),
        short,
        "a 63-char name is its own label value"
    );
    (long, short)
}

fn child_of(name: &str, label: &str, policy: Option<&str>) -> Snapshot {
    let mut s = snapshot_row("team-a", name, &[(CONFIG_LABEL, label)]);
    s.spec.policy_ref = policy.map(|p| PolicyRef {
        name: p.to_string(),
        namespace: None,
    });
    s
}

/// The collision: both policies' children carry the SAME label value. Each
/// policy must see only the children that name it, or its retention and its
/// deletion cascade would delete the other's backups.
#[test]
fn a_label_collision_does_not_hand_one_policys_children_to_another() {
    let (long, short) = colliding_names();
    let of_long = child_of("a", &short, Some(&long));
    let of_short = child_of("b", &short, Some(&short));

    assert!(ChildOwner::Policy(&long).owns(&of_long));
    assert!(!ChildOwner::Policy(&long).owns(&of_short));
    assert!(ChildOwner::Policy(&short).owns(&of_short));
    assert!(!ChildOwner::Policy(&short).owns(&of_long));
}

/// A row that records no owner is trusted only on a label that is the
/// owner's name verbatim. Under a hashed label it could be anyone's.
#[test]
fn a_row_naming_no_owner_is_owned_only_through_an_unhashed_label() {
    let (long, short) = colliding_names();
    let bare = child_of("bare", &short, None);
    assert!(
        ChildOwner::Policy(&short).owns(&bare),
        "the label IS this policy's name"
    );
    assert!(
        !ChildOwner::Policy(&long).owns(&bare),
        "a hash is not proof of ownership"
    );
    // The ordinary case is untouched: a short name, with or without a ref.
    assert!(ChildOwner::Policy("pg").owns(&child_of("x", "pg", None)));
    assert!(ChildOwner::Policy("pg").owns(&child_of("x", "pg", Some("pg"))));
    assert!(!ChildOwner::Policy("pg").owns(&child_of("x", "pg", Some("other"))));
}

/// A schedule's children record it as an owner reference.
#[test]
fn a_schedules_children_are_checked_by_their_owner_reference() {
    let (long, short) = colliding_names();
    let owned_by = |schedule: &str| {
        let mut s = snapshot_row("team-a", "run", &[(SCHEDULE_LABEL, &short)]);
        s.metadata.owner_references = Some(vec![
            k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
                api_version: "kopiur.home-operations.com/v1alpha1".into(),
                kind: "SnapshotSchedule".into(),
                name: schedule.into(),
                uid: "uid".into(),
                ..Default::default()
            },
        ]);
        s
    };
    assert!(ChildOwner::Schedule(&long).owns(&owned_by(&long)));
    assert!(!ChildOwner::Schedule(&long).owns(&owned_by(&short)));
    assert!(ChildOwner::Schedule(&short).owns(&owned_by(&short)));
    assert!(!ChildOwner::Schedule(&short).owns(&owned_by(&long)));
}

/// Through the enumeration itself, on both read paths (store and live LIST):
/// the long policy's population holds its own child and not the colliding
/// policy's.
#[tokio::test]
async fn the_enumeration_drops_a_colliding_policys_children() {
    let (long, short) = colliding_names();
    let rows = vec![
        child_of("mine", &short, Some(&long)),
        child_of("theirs", &short, Some(&short)),
    ];
    let names = |got: Vec<Snapshot>| -> Vec<String> {
        got.iter().map(kube::ResourceExt::name_any).collect()
    };

    // Store path.
    let ctx = Context::test_context(logging_client(
        Arc::new(Mutex::new(Vec::new())),
        StatusCode::NOT_FOUND,
        not_found_body(),
    ));
    prime_snapshot_store(&ctx, rows.clone(), true);
    let got = snapshot_children(&ctx, "team-a", ChildOwner::Policy(&long))
        .await
        .expect("store read");
    assert_eq!(names(got), ["mine"]);

    // Live LIST path (cold store): the apiserver returns both rows for the
    // shared label value.
    let list = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "SnapshotList",
        "metadata": {}, "items": rows,
    });
    let ctx = Context::test_context(kopiur_testkit::json_client(list, "team-a"));
    let got = snapshot_children(&ctx, "team-a", ChildOwner::Policy(&short))
        .await
        .expect("live list");
    assert_eq!(names(got), ["theirs"]);
}
