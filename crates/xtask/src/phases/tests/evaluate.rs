use super::*;

// --- evaluate ---------------------------------------------------------------

#[test]
fn an_uncovered_finding_fails() {
    let findings = scan("let t = matches!(p, Some(SnapshotPhase::Failed));");
    let r = evaluate(&findings, &Allowlist::default());
    assert!(!r.ok());
    assert_eq!(r.uncovered.len(), 1);
    assert!(r.stale.is_empty());
}

#[test]
fn an_allowlisted_finding_passes() {
    let findings = scan("let t = matches!(p, Some(SnapshotPhase::Failed));");
    let allow = allow_of(&[(
        "crates/fixture/src/lib.rs",
        "matches!(p, Some(SnapshotPhase::Failed))",
    )]);
    let r = evaluate(&findings, &allow);
    assert!(r.ok(), "{r:?}");
}

#[test]
fn an_allowlist_entry_matching_nothing_is_stale() {
    // The ratchet direction that forces drainage: once the construct is
    // rewritten, the exemption has to go or the list rots into a rubber stamp.
    let allow = allow_of(&[("crates/fixture/src/lib.rs", "matches!(p, Some(A::B))")]);
    let r = evaluate(&[], &allow);
    assert!(!r.ok());
    assert_eq!(r.stale.len(), 1);
    assert!(r.uncovered.is_empty());
}

#[test]
fn an_entry_for_the_right_snippet_in_the_wrong_file_does_not_cover_it() {
    // An exemption is reviewed in a file; it must not travel.
    let findings = scan("let t = matches!(p, Some(SnapshotPhase::Failed));");
    let allow = allow_of(&[(
        "crates/other/src/lib.rs",
        "matches!(p, Some(SnapshotPhase::Failed))",
    )]);
    let r = evaluate(&findings, &allow);
    assert_eq!(r.uncovered.len(), 1);
    assert_eq!(r.stale.len(), 1);
}

#[test]
fn one_entry_covers_every_identical_construct_in_the_same_file() {
    // Deliberate: `phase != Some(&RestorePhase::Failed)` appears more than once
    // in `restore/direct_restore.rs` for the same reason. One reviewed entry covers them all,
    // and it still goes stale the moment the last one is rewritten.
    let findings = scan(
        "fn a() { if phase != Some(&RestorePhase::Failed) { } }\n\
         fn b() { if phase != Some(&RestorePhase::Failed) { } }\n",
    );
    assert_eq!(findings.len(), 2);
    let allow = allow_of(&[(
        "crates/fixture/src/lib.rs",
        "phase != Some(&RestorePhase::Failed)",
    )]);
    assert!(evaluate(&findings, &allow).ok());
    assert_eq!(evaluate(&[], &allow).stale.len(), 1);
}

#[test]
fn a_duplicated_entry_fails_rather_than_silently_collapsing() {
    // Two entries, one key: only the first is ever consulted, so the second is a
    // reason nobody reads — and deleting the live one would silently promote the
    // duplicate instead of failing.
    let findings = scan("let t = matches!(p, Some(SnapshotPhase::Failed));");
    let allow = allow_of(&[
        (
            "crates/fixture/src/lib.rs",
            "matches!(p, Some(SnapshotPhase::Failed))",
        ),
        (
            "crates/fixture/src/lib.rs",
            "matches!(p,\n    Some(SnapshotPhase::Failed))",
        ),
    ]);
    let r = evaluate(&findings, &allow);
    assert!(!r.ok());
    assert_eq!(r.duplicates.len(), 1);
    assert!(r.uncovered.is_empty() && r.stale.is_empty());
}

#[test]
fn an_entry_written_with_different_whitespace_still_covers() {
    let findings = scan("if phase != Some(&RestorePhase::Failed) { }");
    let allow = allow_of(&[(
        "crates/fixture/src/lib.rs",
        "phase\n  !=\n  Some( &RestorePhase::Failed )",
    )]);
    assert!(evaluate(&findings, &allow).ok(), "reflow-proof matching");
}
