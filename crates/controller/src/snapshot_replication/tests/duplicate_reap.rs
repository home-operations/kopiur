use super::*;

// --- cross-namespace discovered-duplicate reap ------------------------------

fn dup(
    ns: &str,
    name: &str,
    label_origin: Option<Origin>,
    status_origin: Option<Origin>,
    id_label: Option<&str>,
    status_id: Option<&str>,
) -> DuplicateRow {
    DuplicateRow {
        namespace: ns.into(),
        name: name.into(),
        label_origin,
        status_origin,
        snapshot_id_label: id_label.map(str::to_string),
        status_snapshot_id: status_id.map(str::to_string),
    }
}

#[test]
fn duplicate_reap_deletes_only_status_confirmed_matches() {
    let rows = vec![
        // A replicated row whose STATUS confirms its label: the anchor.
        dup(
            "backups",
            "copy-a",
            Some(Origin::Replicated),
            Some(Origin::Replicated),
            Some("k1aaa"),
            Some("k1aaa"),
        ),
        // Its discovered duplicate in ANOTHER namespace: deleted.
        dup(
            "media",
            "disc-a",
            Some(Origin::Discovered),
            Some(Origin::Discovered),
            Some("k1aaa"),
            Some("k1aaa"),
        ),
        // A replicated row whose status does NOT confirm the label (forged
        // or mid-write): its "duplicate" is spared.
        dup(
            "backups",
            "copy-b",
            Some(Origin::Replicated),
            Some(Origin::Replicated),
            Some("k1bbb"),
            Some("k1-other"),
        ),
        dup(
            "media",
            "disc-b",
            Some(Origin::Discovered),
            Some(Origin::Discovered),
            Some("k1bbb"),
            None,
        ),
        // A discovered row with no replicated counterpart: spared.
        dup(
            "media",
            "disc-c",
            Some(Origin::Discovered),
            Some(Origin::Discovered),
            Some("k1ccc"),
            None,
        ),
    ];
    assert_eq!(
        discovered_duplicate_names(&rows),
        vec![("media".to_string(), "disc-a".to_string())]
    );
}

#[test]
fn duplicate_reap_never_touches_unconfirmed_or_foreign_origins() {
    let anchor = dup(
        "backups",
        "copy-a",
        Some(Origin::Replicated),
        Some(Origin::Replicated),
        Some("k1aaa"),
        Some("k1aaa"),
    );
    // A DISCOVERED label whose own status has not landed yet (mid-write):
    // conservatively spared this pass.
    let mid_write = dup(
        "media",
        "disc-mid",
        Some(Origin::Discovered),
        None,
        Some("k1aaa"),
        None,
    );
    // A produced row wearing a forged `discovered` LABEL: its status
    // provenance disagrees, so it is never deleted (labels are forgeable).
    let forged = dup(
        "media",
        "forged",
        Some(Origin::Discovered),
        Some(Origin::Scheduled),
        Some("k1aaa"),
        Some("k1aaa"),
    );
    // An origin this build cannot parse: untouched.
    let unknown = dup("media", "weird", None, None, Some("k1aaa"), None);
    assert!(
        discovered_duplicate_names(&[anchor, mid_write, forged, unknown]).is_empty(),
        "only rows confirmed discovered on BOTH label and status may be reaped"
    );
}
