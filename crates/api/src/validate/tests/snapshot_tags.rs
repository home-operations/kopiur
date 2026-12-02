use super::*;

// --- validate_snapshot_tags ---

fn tags_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn snapshot_tags_clean_pass_and_absent_pass() {
    assert!(validate_snapshot_tags(None).is_empty());
    let tags = tags_of(&[("reason", "pre-upgrade"), ("team", "billing")]);
    assert!(validate_snapshot_tags(Some(&tags)).is_empty());
}

#[test]
fn snapshot_tags_reject_empty_key() {
    let tags = tags_of(&[("", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    assert!(msg.contains("spec.tags"), "{msg}");
    assert!(msg.contains("non-empty"), "{msg}");
}

#[test]
fn snapshot_tags_reject_colon_keys_citing_the_first_colon_split() {
    let tags = tags_of(&[("env:prod", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    let msg = errs[0].to_string();
    // What (the key), why (kopia's first-colon split + the duplicate-key create
    // failure it can trip), fix (colon-free key).
    assert!(msg.contains("env:prod"), "{msg}");
    assert!(msg.contains("contains a colon"), "{msg}");
    assert!(msg.contains("without `:`"), "{msg}");
}

#[test]
fn snapshot_tags_reject_reserved_kopiur_prefix() {
    for key in ["kopiur", "kopiur-meta", "kopiurfoo"] {
        let tags = tags_of(&[(key, "v")]);
        let errs = validate_snapshot_tags(Some(&tags));
        assert_eq!(errs.len(), 1, "{key} must be rejected");
        let msg = errs[0].to_string();
        assert!(msg.contains("reserved"), "{msg}");
        assert!(msg.contains(key), "{msg}");
    }
}

#[test]
fn snapshot_tags_reject_oversize_key_and_value() {
    let long_key = "k".repeat(MAX_SNAPSHOT_TAG_KEY_LEN + 1);
    let errs = validate_snapshot_tags(Some(&tags_of(&[(long_key.as_str(), "v")])));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("63"), "{}", errs[0]);

    let long_value = "v".repeat(MAX_SNAPSHOT_TAG_VALUE_LEN + 1);
    let errs = validate_snapshot_tags(Some(&tags_of(&[("k", long_value.as_str())])));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("256"), "{}", errs[0]);

    // Exactly at the bounds is fine.
    let max_key = "k".repeat(MAX_SNAPSHOT_TAG_KEY_LEN);
    let max_value = "v".repeat(MAX_SNAPSHOT_TAG_VALUE_LEN);
    assert!(
        validate_snapshot_tags(Some(&tags_of(&[(max_key.as_str(), max_value.as_str())])))
            .is_empty()
    );
}

#[test]
fn snapshot_tags_bound_the_count() {
    let pairs: Vec<(String, String)> = (0..=MAX_SNAPSHOT_TAGS)
        .map(|i| (format!("k{i:02}"), "v".to_string()))
        .collect();
    let tags: BTreeMap<String, String> = pairs.into_iter().collect();
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 1);
    assert!(errs[0].to_string().contains("10"), "{}", errs[0]);

    let ok: BTreeMap<String, String> = (0..MAX_SNAPSHOT_TAGS)
        .map(|i| (format!("k{i:02}"), "v".to_string()))
        .collect();
    assert!(validate_snapshot_tags(Some(&ok)).is_empty());
}

#[test]
fn snapshot_tags_accumulate_every_problem() {
    let tags = tags_of(&[("a:b", "v"), ("kopiur-x", "v")]);
    let errs = validate_snapshot_tags(Some(&tags));
    assert_eq!(errs.len(), 2, "{errs:?}");
}

#[test]
fn backup_aggregate_rejects_reserved_tags() {
    let spec = SnapshotSpec {
        policy_ref: None,
        repository: None,
        source: None,
        tags: Some(tags_of(&[("kopiur-meta", "{}")])),
        failure_policy: None,
        description: None,
        deletion_policy: None,
        on_schedule_delete: None,
        pin: false,
        mover: None,
    };
    let errs = validate_backup(&spec, Some(Origin::Manual));
    assert!(
        errs.iter().any(|e| e.to_string().contains("reserved")),
        "{errs:?}"
    );
}
