use super::*;

// --- Rule D: `==` / `!=` compares -------------------------------------------

#[test]
fn rule_d_flags_a_compare_against_a_phase_variant() {
    let f = scan("if phase != Some(&RestorePhase::Failed) { }");
    assert_eq!(rules(&f), vec![Rule::PhaseCompare]);
    assert_eq!(f[0].snippet, "phase != Some(&RestorePhase::Failed)");
}

#[test]
fn rule_d_extracts_a_reflowed_left_operand_whole() {
    let src = "if repo.status\n    .as_ref()\n    .and_then(|s| s.phase.as_ref())\n    != Some(&RepositoryPhase::Degraded)\n{ }";
    let f = scan(src);
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(
        normalize_code(&f[0].snippet),
        normalize_code(
            "repo.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&RepositoryPhase::Degraded)"
        )
    );
}

#[test]
fn rule_d_stops_the_left_operand_at_a_boolean_conjunction() {
    let f = scan("if ok && phase == Some(&SnapshotPhase::Failed) { }");
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(f[0].snippet, "phase == Some(&SnapshotPhase::Failed)");
}

#[test]
fn rule_d_ignores_operators_that_merely_end_in_equals() {
    for src in [
        "if n >= 3 { }",
        "if n <= 3 { }",
        "let x = SnapshotPhase::Failed;",
        "match p { SnapshotPhase::Failed => 1, SnapshotPhase::Running => 0 }",
    ] {
        assert!(scan(src).is_empty(), "false hit on {src:?}");
    }
}

#[test]
fn rule_d_ignores_a_compare_against_an_unrelated_enum() {
    assert!(scan("if kind == RepositoryKind::Repository { }").is_empty());
}

#[test]
fn rule_d_is_immune_to_a_scrubbed_comment() {
    let raw = "// was `phase == Some(&SnapshotPhase::Failed)`, now exhaustive\nlet a = 1;\n";
    assert!(scan(&crate::scan::scrub_lines(raw)).is_empty());
}
