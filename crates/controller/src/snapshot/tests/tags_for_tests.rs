// --- tags_for: user tags merged under the reserved operator tags -----------

use super::*;

fn backup_with_tags(pairs: &[(&str, &str)]) -> kopiur_api::Snapshot {
    // SnapshotSpec derives no Default; an empty spec via the wire shape.
    let empty: kopiur_api::SnapshotSpec = serde_json::from_value(serde_json::json!({})).unwrap();
    let mut snap = kopiur_api::Snapshot::new("b", empty);
    if !pairs.is_empty() {
        snap.spec.tags = Some(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
    }
    snap
}

#[test]
fn no_user_tags_yields_only_the_reserved_config_tag() {
    let tags = tags_for(&backup_with_tags(&[]), &sample_policy());
    assert_eq!(tags.len(), 1);
    assert_eq!(tags.get("kopiur:config").map(String::as_str), Some("pg"));
}

#[test]
fn user_tags_are_merged_and_reserved_wins_last() {
    let backup = backup_with_tags(&[("reason", "pre-upgrade"), ("team", "billing")]);
    let tags = tags_for(&backup, &sample_policy());
    assert_eq!(tags.get("reason").map(String::as_str), Some("pre-upgrade"));
    assert_eq!(tags.get("team").map(String::as_str), Some("billing"));
    assert_eq!(
        tags.get("kopiur:config").map(String::as_str),
        Some("pg"),
        "reserved tag must be present and authoritative"
    );
}

#[test]
fn invalid_stored_keys_are_skipped_never_fatal() {
    // Pre-validator stored objects can carry anything; the build path skips
    // (warn) rather than failing the backup of a stored object.
    let long_key = "k".repeat(64);
    let long_value = "v".repeat(257);
    let backup = backup_with_tags(&[
        ("env:prod", "colon"),        // first-colon mangled + reserved-collision risk
        ("kopiur-meta", "spoof"),     // reserved prefix
        (long_key.as_str(), "v"),     // oversize key
        ("big", long_value.as_str()), // oversize value
        ("", "empty"),                // empty key
        ("ok", "kept"),
    ]);
    let tags = tags_for(&backup, &sample_policy());
    assert_eq!(tags.get("ok").map(String::as_str), Some("kept"));
    assert_eq!(
        tags.len(),
        2,
        "only the valid user tag + the reserved tag: {tags:?}"
    );
}

#[test]
fn user_tags_are_capped_at_the_admission_bound() {
    let pairs: Vec<(String, String)> = (0..15)
        .map(|i| (format!("k{i:02}"), "v".to_string()))
        .collect();
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let tags = tags_for(&backup_with_tags(&refs), &sample_policy());
    // 10 user tags + the reserved config tag.
    assert_eq!(tags.len(), kopiur_api::validate::MAX_SNAPSHOT_TAGS + 1);
    assert!(tags.contains_key("kopiur:config"));
}
