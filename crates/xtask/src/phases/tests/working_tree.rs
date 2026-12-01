use super::*;

// --- the real working tree --------------------------------------------------

/// The test that actually fails CI when someone adds a non-exhaustive phase
/// construct. `cargo xtask check-phases` is the same computation with a report.
#[test]
fn every_phase_construct_is_exhaustive_or_allowlisted() {
    let allow = Allowlist::load().expect("phase-allowlist.yaml");
    let findings = collect().expect("workspace sources");
    let report = evaluate(&findings, &allow);
    assert!(
        report.ok(),
        "phase ratchet failed.\n\
         uncovered (flagged, no reviewed exemption): {:#?}\n\
         stale (exemption matches nothing — delete it): {:#?}\n\
         duplicate (a (file, snippet) listed twice — merge them): {:#?}\n\
         Run `cargo xtask check-phases` for the full explanation.",
        report.uncovered,
        report.stale,
        report.duplicates
    );
}

#[test]
fn rules_a_and_b_are_fully_paid_down() {
    // The #359 paydown left ZERO `matches!` and ZERO `_ =>` over a phase enum.
    // The last two Rule A sites became `SnapshotPhase::is_unknown` /
    // `RestorePhase::is_unknown`, which moves the exhaustive `match` into
    // `crates/api` where the compiler — not this ratchet — enforces it. Both
    // counts are asserted at zero rather than allowlisted, because an exemption
    // that can be zero should be.
    let findings = collect().expect("workspace sources");
    for rule in [Rule::NonExhaustiveMatches, Rule::WildcardArm] {
        let hits: Vec<&Finding> = findings.iter().filter(|f| f.rule == rule).collect();
        assert!(
            hits.is_empty(),
            "Rule {} is meant to stay empty; got {hits:#?}",
            rule.id()
        );
    }
}

#[test]
fn every_allowlist_entry_carries_a_real_reason() {
    let allow = Allowlist::load().expect("phase-allowlist.yaml");
    assert!(!allow.allow.is_empty());
    for e in &allow.allow {
        assert!(
            e.reason.trim().len() > 40,
            "entry `{}` / `{}` needs a real reason, got {:?}",
            e.file,
            e.snippet,
            e.reason
        );
        assert!(
            e.file.starts_with("crates/") && !e.file.contains('\\'),
            "entry file must be workspace-relative with `/`: {:?}",
            e.file
        );
    }
}
