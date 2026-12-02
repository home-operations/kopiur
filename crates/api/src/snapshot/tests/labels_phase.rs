use super::*;

#[test]
fn origin_label_value_matches_the_serde_encoding() {
    // Hard-coded ALL-variants array: adding a variant without classifying
    // it here fails the length check, and the serde/label/parse trio must
    // agree byte-for-byte for every variant.
    let all = [
        Origin::Scheduled,
        Origin::Manual,
        Origin::Discovered,
        Origin::Adopted,
        Origin::Replicated,
    ];
    assert_eq!(Origin::ALL, all, "Origin::ALL must list every variant");
    for origin in all {
        assert_eq!(
            serde_json::to_value(origin).unwrap(),
            origin.label_value(),
            "{origin:?}"
        );
    }
}

#[test]
fn origin_parse_is_the_exact_inverse_of_label_value() {
    for origin in [
        Origin::Scheduled,
        Origin::Manual,
        Origin::Discovered,
        Origin::Adopted,
        Origin::Replicated,
    ] {
        assert_eq!(
            Origin::parse(origin.label_value()),
            Some(origin),
            "{origin:?}"
        );
    }
    // Unknown strings never resolve — in particular never to Manual, the
    // pre-parse default that would mint a backup Job for a foreign row.
    for garbage in ["", "Manual", "SCHEDULED", "replicated ", "garbage"] {
        assert_eq!(Origin::parse(garbage), None, "{garbage:?}");
    }
}

#[test]
fn backup_phase_all_covers_every_variant_uniquely() {
    // Guards the enumerate-and-reset contract: every variant is in ALL with
    // a unique, non-empty label. A new variant added without updating ALL
    // makes this fail (and `label`'s exhaustive match won't compile at all).
    let labels: Vec<&str> = SnapshotPhase::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(SnapshotPhase::ALL.len(), 7);
    assert!(labels.iter().all(|l| !l.is_empty()));
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), labels.len(), "phase labels must be unique");
    // Default is reachable through ALL.
    assert!(SnapshotPhase::ALL.contains(&SnapshotPhase::default()));
}

#[test]
fn snapshot_terminal_set_is_pinned() {
    // Tripwire for the classifier every consumer (doctor, metrics, the
    // schedule's concurrency accounting) must agree on. Driven off ALL so a
    // NEW variant cannot join without a deliberate decision here — the
    // `is_terminal` match won't compile until it is classified, and this
    // assertion won't pass until the expected set is updated.
    let terminal: Vec<&str> = SnapshotPhase::ALL
        .iter()
        .filter(|p| p.is_terminal())
        .map(|p| p.label())
        .collect();
    assert_eq!(terminal, ["Succeeded", "Failed", "Discovered", "Unchanged"]);
    let in_flight: Vec<&str> = SnapshotPhase::ALL
        .iter()
        .filter(|p| !p.is_terminal())
        .map(|p| p.label())
        .collect();
    // `Deleting` stays here on purpose: a wedged finalizer is in-flight work.
    assert_eq!(in_flight, ["Pending", "Running", "Deleting"]);
}
