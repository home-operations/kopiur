use super::*;

// --- normalization ----------------------------------------------------------

#[test]
fn a_rustfmt_reflow_does_not_change_a_snippet_key() {
    // The property the whole allowlist rests on: the same expression laid out
    // by rustfmt two different ways has to be the same exemption.
    let one_line =
        "repo.status.as_ref().and_then(|s| s.phase.as_ref()) != Some(&RepositoryPhase::Degraded)";
    let reflowed = "repo.status\n    .as_ref()\n    .and_then(|s| s.phase.as_ref())\n    != Some(&RepositoryPhase::Degraded)";
    assert_eq!(normalize_code(one_line), normalize_code(reflowed));
    // …but two genuinely different expressions must not collide.
    assert_ne!(
        normalize_code(one_line),
        normalize_code(
            "repo.status.as_ref().and_then(|s| s.phase.as_ref()) == Some(&RepositoryPhase::Degraded)"
        )
    );
}

#[test]
fn normalize_code_keeps_the_spaces_that_carry_meaning() {
    assert_eq!(normalize_code("x as u8 == P::A"), "x as u8==P::A");
    assert_eq!(normalize_code("_ if n > 3 =>"), "_ if n>3=>");
}

// --- mentions_enum ----------------------------------------------------------

#[test]
fn mentions_enum_needs_a_variant_path_not_a_type_mention() {
    let e = ["SnapshotPhase"];
    assert!(mentions_enum("SnapshotPhase::Failed", &e));
    assert!(mentions_enum("kopiur_api::SnapshotPhase::Failed", &e));
    // A type annotation is not dispatch.
    assert!(!mentions_enum("phase: Option<SnapshotPhase>", &e));
    // A longer identifier that merely ends with the name is a different type.
    assert!(!mentions_enum("MySnapshotPhase::Failed", &e));
    assert!(!mentions_enum("", &e));
}

#[test]
fn the_enum_list_does_not_confuse_repository_with_repository_replication() {
    // `RepositoryPhase` is not a prefix of `RepositoryReplicationPhase`, but a
    // sloppy substring rule would report the wrong enum for both.
    assert!(!mentions_enum(
        "RepositoryReplicationPhase::Failed",
        &["RepositoryPhase"]
    ));
    assert!(mentions_enum(
        "RepositoryReplicationPhase::Failed",
        &["RepositoryReplicationPhase"]
    ));
}
