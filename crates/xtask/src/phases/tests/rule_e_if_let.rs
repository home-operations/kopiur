use super::*;

// --- Rule E: `if let` probes ------------------------------------------------

#[test]
fn rule_e_flags_an_if_let_naming_a_phase_variant() {
    let f = scan("if let Some(SnapshotPhase::Unknown(raw)) = phase { warn(raw); }");
    assert_eq!(rules(&f), vec![Rule::IfLetProbe]);
    assert_eq!(f[0].snippet, "if let Some(SnapshotPhase::Unknown(raw)) =");
}

#[test]
fn rule_e_covers_the_spellings_the_other_rules_cannot_see() {
    // The whole point: none of these contains a `matches!`, a `match` block or
    // an `==`, so each would otherwise be invisible to A, B and D alike.
    for src in [
        "if let Some(p @ RepositoryPhase::Unknown(_)) = phase { }",
        "while let Some(RestorePhase::Restoring) = next() { }",
        "let Some(SnapshotPhase::Failed) = phase else { return; };",
    ] {
        assert_eq!(rules(&scan(src)), vec![Rule::IfLetProbe], "{src}");
    }
}

#[test]
fn rule_e_ignores_a_let_whose_pattern_names_no_phase() {
    for src in [
        "let x = SnapshotPhase::Failed;",
        "if let Some(kind) = repo.kind { }",
        "if let Some(RepositoryKind::Repository) = k { }",
        // The named-predicate form, which moves the exhaustive match into
        // `crates/api`. Invisible here, and that is the documented trade.
        "if let Some(p) = phase.filter(|p| p.is_unknown()) { }",
    ] {
        assert!(scan(src).is_empty(), "false hit on {src:?}");
    }
}

#[test]
fn rule_e_keeps_the_if_prefix_across_a_line_break() {
    // rustfmt can put `if` and `let` on separate lines. Losing the `if ` would
    // silently change the allowlist key, turning a reviewed exemption into a
    // simultaneous stale + uncovered pair for no reason.
    let one_line = scan("if let Some(SnapshotPhase::Failed) = p { }");
    let reflowed = scan("if\n    let Some(SnapshotPhase::Failed) = p { }");
    assert_eq!(one_line.len(), 1);
    assert_eq!(reflowed.len(), 1);
    assert_eq!(one_line[0].snippet, reflowed[0].snippet);
    assert_eq!(one_line[0].snippet, "if let Some(SnapshotPhase::Failed) =");
}

#[test]
fn rule_e_stops_the_pattern_at_the_binding_equals() {
    // Not at a comparison, and not at a struct pattern's braces.
    assert_eq!(let_patterns("if let Some(p) = a == b { }")[0].1, "Some(p)");
    assert_eq!(
        let_patterns("let Foo { a, b } = mk();")[0].1,
        "Foo { a, b }"
    );
}
