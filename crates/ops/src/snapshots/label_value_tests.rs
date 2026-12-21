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
    assert_eq!(policy_of(&snap), Some(policy.as_str()));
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
