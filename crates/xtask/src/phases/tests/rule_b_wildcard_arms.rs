use super::*;

// --- Rule B: wildcard arms --------------------------------------------------

#[test]
fn rule_b_flags_a_wildcard_arm_over_a_phase_enum() {
    let f = scan("match p { SnapshotPhase::Failed => 1, _ => 0 }");
    assert_eq!(rules(&f), vec![Rule::WildcardArm]);
    assert_eq!(f[0].snippet, "match p … _ =>");
}

#[test]
fn rule_b_flags_a_guarded_wildcard_arm() {
    let f = scan("match p { SnapshotPhase::Failed => 1, _ if n > 3 => 2, _ => 0 }");
    assert_eq!(f.len(), 2, "both wildcard heads: {f:?}");
    assert!(f.iter().any(|x| x.snippet.ends_with("_ if n > 3 =>")));
}

#[test]
fn rule_b_ignores_an_exhaustive_match() {
    assert!(scan("match p { SnapshotPhase::Failed => 1, SnapshotPhase::Running => 0 }").is_empty());
}

#[test]
fn rule_b_ignores_a_wildcard_over_an_unrelated_enum() {
    assert!(scan("match k { RepositoryKind::Repository => 1, _ => 0 }").is_empty());
}

#[test]
fn rule_b_charges_a_wrapper_wildcard_because_every_phase_is_an_option() {
    // THE case this rule exists for after #351: nothing in this repo matches a
    // bare `Phase`, it is always `Option<&Phase>`, so `Some(_)` — not `_` — is
    // the natural way to write the next swallowed variant.
    let f = scan("match p { Some(SnapshotPhase::Failed) => 1, Some(_) => 0, None => 2 }");
    assert_eq!(rules(&f), vec![Rule::WildcardArm], "got {f:?}");
    assert_eq!(f[0].snippet, "match p … Some(_) =>");
}

#[test]
fn rule_b_charges_other_single_payload_wrappers_too() {
    for arm in [
        "Ok(_) => 0",
        "&_ => 0",
        "Some(&_) => 0",
        "Some(_) if n > 1 => 0",
    ] {
        let src = format!("match p {{ Some(SnapshotPhase::Failed) => 1, {arm}, Other => 2 }}");
        assert_eq!(
            rules(&scan(&src)),
            vec![Rule::WildcardArm],
            "wrapper wildcard not charged: {arm}"
        );
    }
}

#[test]
fn rule_b_does_not_charge_a_named_variant_with_a_binding_hole() {
    // `SnapshotPhase::Unknown(_)` is shaped like `Ctor(_)` but names a SPECIFIC
    // variant — it is exhaustive-match code, not a catch-all. Charging it would
    // make the rule fire on exactly the code it exists to encourage. That is why
    // shape alone is not enough and the enum check is the second half.
    let f = scan("match p { SnapshotPhase::Unknown(_) => 1, SnapshotPhase::Failed => 0 }");
    assert!(f.is_empty(), "got {f:?}");
    let f =
        scan("match p { Some(SnapshotPhase::Unknown(_)) => 1, Some(SnapshotPhase::Failed) => 0 }");
    assert!(f.is_empty(), "got {f:?}");
    // …and the two halves really are pulling in opposite directions here.
    assert!(pattern_is_wildcard_shape("SnapshotPhase::Unknown(_)"));
    assert!(mentions_enum("SnapshotPhase::Unknown(_)", &enums()));
}

#[test]
fn rule_b_over_reports_a_wildcard_over_a_non_phase_scrutinee() {
    // DECLARED LIMIT, pinned so it stays visible instead of becoming folklore.
    // Rule B has no type information: it asks whether the block names a phase at
    // its own level and has a wildcard alternative. A `Result` match whose ARM
    // BODIES produce phases satisfies both, so this exhaustive, correct code is
    // charged twice. Zero occurrences in the tree today; the remedy is an
    // allowlist entry with a reason, which is the right cost for a shape this
    // rare — the alternative is type inference, and a scanner that guesses types
    // would start UNDER-reporting the case Rule B exists for.
    let f =
        scan("match res { Ok(_) => SnapshotPhase::Succeeded, Err(_) => SnapshotPhase::Failed }");
    assert_eq!(f.len(), 2, "the declared over-report changed shape: {f:?}");
    assert!(f.iter().all(|x| x.rule == Rule::WildcardArm));
}

#[test]
fn rule_b_does_not_charge_a_tuple_hole() {
    // A tuple's holes are positional, not a catch-all. Pinned because the
    // wrapper rule above is the obvious way to break this.
    assert!(!pattern_is_wildcard_shape("(_, _)"));
    let f = scan("match (p, j) { (SnapshotPhase::Failed, _) => 1, (_, _) => 0 }");
    assert!(f.is_empty(), "got {f:?}");
}

#[test]
fn rule_b_does_not_mistake_a_binding_hole_for_a_wildcard_arm() {
    // `_` inside a pattern, and `_` as an ignored binding, are not arms.
    assert!(
        scan("match p { SnapshotPhase::Unknown(_) => 1, SnapshotPhase::Failed => 0 }").is_empty()
    );
    assert!(
        scan("match p { (SnapshotPhase::Failed, _) => 1, (SnapshotPhase::Running, _) => 0 }")
            .is_empty()
    );
    assert!(scan("match p { SnapshotPhase::Failed => { let _unused = 1; } }").is_empty());
}

#[test]
fn rule_b_masks_a_nested_match_so_the_wildcard_is_charged_to_the_inner_one() {
    // The outer match must NOT be reported for the inner match's `_ =>`, and
    // the inner one must be — and only once.
    let src = "match a { Outer::X => { match p { SnapshotPhase::Failed => 1, _ => 0 } } }";
    let f = scan(src);
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(f[0].snippet, "match p … _ =>");
}

#[test]
fn rule_b_reports_the_outer_match_when_the_wildcard_is_its_own() {
    let src =
        "match p { SnapshotPhase::Failed => { match q { Inner::A => 1, Inner::B => 2 } } _ => 0 }";
    let f = scan(src);
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(f[0].snippet, "match p … _ =>");
}

#[test]
fn rule_b_sees_an_arm_that_follows_a_braced_body_without_a_comma() {
    // `A => { … } _ => …` — the arm boundary is the closing brace, not a comma.
    let f = scan("match p { SnapshotPhase::Failed => { go(); } _ => 0 }");
    assert_eq!(f.len(), 1, "got {f:?}");
}

#[test]
fn rule_b_flags_an_or_pattern_wildcard() {
    let f = scan("match p { SnapshotPhase::Failed | _ => 1 }");
    assert_eq!(rules(&f), vec![Rule::WildcardArm]);
}

#[test]
fn rule_b_reports_the_line_of_the_wildcard_not_of_the_match() {
    let src =
        "fn f() {\n    match p {\n        SnapshotPhase::Failed => 1,\n        _ => 0,\n    }\n}\n";
    let f = scan(src);
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(f[0].line, 4);
}

#[test]
fn rule_b_ignores_a_scrutinee_brace_inside_a_closure() {
    // `match v.iter().map(|x| { x }).count() { … }` — the block's `{` is the one
    // after the call, not the one in the closure.
    let src = "match v.iter().map(|x| { x }).count() { SnapshotPhase::Failed => 1, _ => 0 }";
    let f = scan(src);
    assert_eq!(f.len(), 1, "got {f:?}");
    assert!(f[0].snippet.starts_with("match v.iter()"), "got {f:?}");
}
