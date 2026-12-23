use super::*;

// --- config_label_stamp (pure) ---------------------------------------------

fn policy_ref(name: &str, namespace: Option<&str>) -> PolicyRef {
    PolicyRef {
        name: name.to_string(),
        namespace: namespace.map(str::to_string),
    }
}

#[test]
fn manual_same_ns_ref_with_no_labels_map_stamps() {
    let r = policy_ref("nightly", None);
    assert_eq!(
        config_label_stamp(Origin::Manual, Some(&r), "billing", None),
        Some("nightly".to_string())
    );
}

#[test]
fn manual_ref_with_existing_labels_map_missing_key_stamps() {
    let r = policy_ref("nightly", None);
    let existing = labels(&[("some-other", "label")]);
    assert_eq!(
        config_label_stamp(Origin::Manual, Some(&r), "billing", Some(&existing)),
        Some("nightly".to_string())
    );
}

#[test]
fn label_already_present_is_a_no_op_regardless_of_value() {
    let r = policy_ref("nightly", None);
    let existing = labels(&[(api::consts::CONFIG_LABEL, "some-other-policy")]);
    assert_eq!(
        config_label_stamp(Origin::Manual, Some(&r), "billing", Some(&existing)),
        None
    );
}

#[test]
fn explicit_cross_namespace_ref_is_a_no_op() {
    let r = policy_ref("nightly", Some("other-ns"));
    assert_eq!(
        config_label_stamp(Origin::Manual, Some(&r), "billing", None),
        None
    );
}

#[test]
fn explicit_same_namespace_ref_still_stamps() {
    let r = policy_ref("nightly", Some("billing"));
    assert_eq!(
        config_label_stamp(Origin::Manual, Some(&r), "billing", None),
        Some("nightly".to_string())
    );
}

#[test]
fn absent_policy_ref_is_a_no_op() {
    assert_eq!(
        config_label_stamp(Origin::Manual, None, "billing", None),
        None
    );
}

#[test]
fn discovered_origin_is_a_no_op_even_with_a_ref() {
    let r = policy_ref("nightly", None);
    assert_eq!(
        config_label_stamp(Origin::Discovered, Some(&r), "billing", None),
        None
    );
}

#[test]
fn replicated_origin_is_a_no_op_even_with_a_ref() {
    // A replication copy CR carries no policyRef by contract; even a
    // hand-made one must never earn the config label — that label is what
    // enrolls a row in a policy's GFS retention/cascade, and GFS must
    // never select replicated rows.
    let r = policy_ref("nightly", None);
    assert_eq!(
        config_label_stamp(Origin::Replicated, Some(&r), "billing", None),
        None
    );
}

// --- backup_origin: total parse, None for unrecognized markers -------------

#[test]
fn backup_origin_no_marker_is_manual_and_known_markers_parse() {
    let meta = ObjectMeta::default();
    assert_eq!(backup_origin(&meta, &json!({})), Some(Origin::Manual));
    for origin in Origin::ALL {
        let meta = ObjectMeta {
            labels: Some(labels(&[(api::consts::ORIGIN_LABEL, origin.label_value())])),
            ..Default::default()
        };
        assert_eq!(
            backup_origin(&meta, &json!({})),
            Some(*origin),
            "{origin:?}"
        );
    }
}

#[test]
fn backup_origin_unrecognized_marker_is_none_never_manual() {
    // The webhook twin of the controller's resolve_origin fix: an unknown
    // origin string must not be admitted with the Manual surface (Delete
    // default + config label).
    let meta = ObjectMeta {
        labels: Some(labels(&[(api::consts::ORIGIN_LABEL, "frobnicated")])),
        ..Default::default()
    };
    assert_eq!(backup_origin(&meta, &json!({})), None);
    // status wins and parses totally too.
    let meta = ObjectMeta::default();
    assert_eq!(
        backup_origin(&meta, &json!({ "status": { "origin": "replicated" } })),
        Some(Origin::Replicated)
    );
    assert_eq!(
        backup_origin(&meta, &json!({ "status": { "origin": "shinynew" } })),
        None
    );
}

#[test]
fn scheduled_origin_with_ref_stamps_same_as_manual() {
    // Harmless idempotent parity with the schedule controller, which already
    // stamps this label itself — this codepath is a no-op there in practice.
    let r = policy_ref("nightly", None);
    assert_eq!(
        config_label_stamp(Origin::Scheduled, Some(&r), "billing", None),
        Some("nightly".to_string())
    );
}

// --- config_label_op (ops-building) -----------------------------------------

fn add_op(op: PatchOperation) -> AddOperation {
    match op {
        PatchOperation::Add(add) => add,
        other => panic!("expected an Add op, got {other:?}"),
    }
}

#[test]
fn config_label_op_creates_the_labels_map_when_absent() {
    let meta = ObjectMeta::default();
    let op = add_op(config_label_op(&meta, "nightly"));
    assert_eq!(op.path.to_string(), "/metadata/labels");
    assert_eq!(
        op.value,
        json!({ "kopiur.home-operations.com/config": "nightly" })
    );
}

#[test]
fn config_label_op_adds_just_the_key_when_the_map_already_exists() {
    let meta = ObjectMeta {
        labels: Some(labels(&[("some-other", "label")])),
        ..Default::default()
    };
    let op = add_op(config_label_op(&meta, "nightly"));
    // The slash in the label key must be RFC 6901 ("~1") escaped.
    assert_eq!(
        op.path.to_string(),
        "/metadata/labels/kopiur.home-operations.com~1config"
    );
    assert_eq!(op.value, json!("nightly"));
}

#[test]
fn a_100_char_policy_name_stamps_the_bounded_label_value() {
    // #887: a raw 100-char value would make the apiserver reject the whole
    // Snapshot; the operator selects a policy's children by `label_value`.
    let long = "p".repeat(100);
    let r = policy_ref(&long, None);
    let stamped = config_label_stamp(Origin::Manual, Some(&r), "billing", None).expect("stamps");
    assert!(stamped.len() <= 63, "{stamped}");
    assert_eq!(stamped, api::naming::label_value(&long));
}
