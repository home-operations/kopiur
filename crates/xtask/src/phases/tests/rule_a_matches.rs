use super::*;

// --- Rule A: `matches!` -----------------------------------------------------

#[test]
fn rule_a_flags_a_matches_over_a_phase_enum() {
    let f = scan("let t = matches!(phase, Some(SnapshotPhase::Failed));");
    assert_eq!(rules(&f), vec![Rule::NonExhaustiveMatches]);
    assert_eq!(f[0].snippet, "matches!(phase, Some(SnapshotPhase::Failed))");
    assert_eq!(f[0].line, 1);
}

#[test]
fn rule_a_ignores_a_matches_over_an_unrelated_enum() {
    // The workspace is full of these (`matches!(scope, WatchScope::Cluster)`);
    // flagging them would make the check noise.
    assert!(scan("let c = matches!(scope, WatchScope::Cluster);").is_empty());
    // Including the deliberately-out-of-scope `HookPhase` name collision.
    assert!(scan("let p = matches!(h, HookPhase::Before);").is_empty());
}

#[test]
fn rule_a_extracts_arguments_by_balanced_parens_not_the_first_close() {
    let f = scan("if matches!(p, Some(SnapshotPhase::Deleting)) && ok(x) { }");
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].snippet, "matches!(p, Some(SnapshotPhase::Deleting))");
}

#[test]
fn rule_a_survives_a_comment_containing_a_paren_inside_the_arguments() {
    // The `sweep.rs` shape: a `// …)` comment sitting between the arguments. A
    // naive scan-to-the-next-`)` extractor cuts the call in half here; scrubbing
    // first plus balanced parens does not.
    let raw = "let t = matches!(\n    phase, // terminal (per #351)\n    Some(SnapshotPhase::Unchanged)\n);";
    let f = scan(&crate::scan::scrub_lines(raw));
    assert_eq!(f.len(), 1, "got {f:?}");
    assert_eq!(
        f[0].snippet,
        "matches!( phase, Some(SnapshotPhase::Unchanged) )"
    );
    assert_eq!(f[0].line, 1);
}

#[test]
fn rule_a_ignores_a_char_literal_paren_in_the_arguments() {
    let f = scan("let t = matches!(c, Sep(')') ) || phase_is(SnapshotPhase::Failed);");
    // The `matches!` names no phase enum; the balanced scan must not have run
    // away past the char literal and swallowed the following call.
    assert!(f.is_empty(), "got {f:?}");
}

#[test]
fn an_escaped_quote_char_literal_does_not_end_one_char_early() {
    fn cs(s: &str) -> Vec<char> {
        s.chars().collect()
    }
    // `'\''` is the one char literal whose BODY is a quote. Ending it there
    // hands its real terminator back to the scanner as the opening of a new
    // literal, which then eats the char after it — below, the `)` that closes
    // the argument group, so Rule A's extraction stops mid-`matches!`.
    assert_eq!(char_lit_end(&cs("'\\''"), 0), Some(3));
    assert_eq!(char_lit_end(&cs("'\\n'"), 0), Some(3));
    assert_eq!(char_lit_end(&cs("'\\u{7d}'"), 0), Some(7));
    assert_eq!(char_lit_end(&cs("'a'"), 0), Some(2));
    assert_eq!(
        char_lit_end(&cs("'a"), 0),
        None,
        "a lifetime, not a literal"
    );
    // The consequence, in the balanced scan every rule leans on.
    assert_eq!(balanced(&cs("('\\'',')')"), 0, '(', ')'), Some(10));
}

#[test]
fn rule_a_recognizes_all_three_macro_delimiters() {
    // `matches![…]` / `matches!{…}` are identical to the compiler, so a rule
    // that only knew `(` could be sidestepped by a formatting choice.
    for src in [
        "let t = matches!(p, SnapshotPhase::Failed);",
        "let t = matches![p, SnapshotPhase::Failed];",
        "let t = matches!{p, SnapshotPhase::Failed};",
    ] {
        assert_eq!(rules(&scan(src)), vec![Rule::NonExhaustiveMatches], "{src}");
    }
}

#[test]
fn rule_a_is_immune_to_a_scrubbed_comment_or_string() {
    // A doc comment showing the very construct the ratchet flags is not code.
    let raw = "/// Do not write `matches!(p, SnapshotPhase::Failed)`.\n\
               fn f() { let s = \"matches!(p, SnapshotPhase::Failed)\"; }\n";
    assert!(scan(&crate::scan::scrub_lines(raw)).is_empty());
}
