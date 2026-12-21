//! #887: the policy filter selects on the same (bounded) label value the
//! operator, the CLI and the webhook stamp — for a policy name of any length.

use super::*;
use crate::actions::snapshot::{SnapshotNowRequest, build_snapshot};
use chrono::TimeZone;

fn manual_snapshot_for(policy: &str) -> Snapshot {
    let req = SnapshotNowRequest {
        policy: policy.into(),
        name: Some("manual-1".into()),
        tags: vec![],
        deletion_policy: None,
        pin: false,
        description: None,
        failure_policy: None,
        repository: None,
    };
    let at = chrono::Utc
        .with_ymd_and_hms(2026, 12, 21, 12, 0, 0)
        .unwrap();
    build_snapshot(&req, "media", at)
}

#[test]
fn a_100_char_policy_filter_selects_the_bounded_label_the_cli_stamps() {
    let policy = "p".repeat(100);
    let snap = manual_snapshot_for(&policy);
    let stamped = &snap.metadata.labels.as_ref().expect("labels")[CONFIG_LABEL];
    assert!(stamped.len() <= 63, "{stamped}");
    let filter = SnapshotListFilter {
        policy: Some(policy.clone()),
        origin: None,
    };
    assert_eq!(
        label_selector(&filter).as_deref(),
        Some(format!("{CONFIG_LABEL}={stamped}").as_str())
    );
    assert!(matches_filter(&snap, &filter));
    // The display falls back to the spec, never the one-way label value.
    assert_eq!(policy_of(&snap), Some(PolicyOf::Named(policy.as_str())));
}

#[test]
fn a_short_policy_filter_is_byte_identical() {
    let filter = SnapshotListFilter {
        policy: Some("nightly".into()),
        origin: None,
    };
    assert_eq!(
        label_selector(&filter).as_deref(),
        Some(format!("{CONFIG_LABEL}=nightly").as_str())
    );
}

/// A label-only row (no `spec.policyRef`) of a policy named over 63
/// characters carries only the hash. It still belongs to that policy (the
/// policy page must list it), and its policy column must not pass the hash
/// off as a name.
#[test]
fn a_label_only_row_of_a_long_policy_is_attributed_and_shown_as_hashed() {
    let policy = "p".repeat(100);
    let mut snap = manual_snapshot_for(&policy);
    snap.spec.policy_ref = None;
    let label = kopiur_api::naming::label_value(&policy);

    assert!(taken_under(&snap, &policy), "the policy page lists it");
    assert!(!taken_under(&snap, "other"));
    let shown = policy_of(&snap).expect("a policy column");
    assert_eq!(shown, PolicyOf::HashedLabel(&label));
    assert_eq!(shown.name(), None, "a hash is never offered as a name");
    assert_eq!(shown.to_string(), format!("{label} (hashed)"));
}

/// `spec.policyRef` decides when present, whatever the label says, and a
/// short name behaves exactly as before.
#[test]
fn taken_under_reads_the_spec_first_then_the_bounded_label() {
    let long = "p".repeat(100);
    let with_ref = manual_snapshot_for(&long);
    assert!(taken_under(&with_ref, &long));
    assert_eq!(policy_of(&with_ref), Some(PolicyOf::Named(&long)));
    assert_eq!(policy_of(&with_ref).map(|p| p.to_string()), Some(long));

    let mut label_only = manual_snapshot_for("nightly");
    label_only.spec.policy_ref = None;
    assert!(taken_under(&label_only, "nightly"));
    assert!(!taken_under(&label_only, "weekly"));
    assert_eq!(policy_of(&label_only), Some(PolicyOf::Named("nightly")));

    // The spec wins over a label that was rewritten without it.
    let mut relabelled = manual_snapshot_for("as-written");
    relabelled
        .metadata
        .labels
        .get_or_insert_with(Default::default)
        .insert(CONFIG_LABEL.to_string(), "relabelled".to_string());
    assert!(taken_under(&relabelled, "as-written"));
    assert!(!taken_under(&relabelled, "relabelled"));
}
