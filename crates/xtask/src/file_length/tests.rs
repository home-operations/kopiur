//! Unit tests for the file-length and inline-test ratchet.
//!
//! [`check`] is pure over `(path, text)` pairs and a [`Baseline`], so every
//! verdict is testable without touching disk. Both directions of wrong matter:
//! a **miss** (a grown file, a new inline test module) is the ratchet silently
//! not working; a **false hit** (an exempt file, a `mod tests;` declaration, a
//! `#[cfg(test)]` inside a string) makes the gate unusable.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// A file of exactly `n` lines, as `wc -l` counts them.
fn lines(n: usize) -> String {
    "x\n".repeat(n)
}

fn file(path: &str, text: String) -> (String, String) {
    (path.to_string(), text)
}

fn baseline_of(entries: &[(&str, usize)], inline: &[&str]) -> Baseline {
    Baseline {
        entries: entries
            .iter()
            .map(|(f, n)| ((*f).to_string(), *n))
            .collect::<BTreeMap<_, _>>(),
        inline_tests: inline
            .iter()
            .map(|f| (*f).to_string())
            .collect::<BTreeSet<_>>(),
    }
}

const RS: &str = "crates/controller/src/big.rs";

// --- counting ---------------------------------------------------------------

#[test]
fn count_lines_is_wc_l() {
    assert_eq!(count_lines("a\nb\n"), 2);
    assert_eq!(count_lines("a\nb"), 1);
    assert_eq!(count_lines(""), 0);
}

// --- the cap ----------------------------------------------------------------

#[test]
fn a_file_at_the_cap_passes() {
    let f = [file(RS, lines(MAX_LINES))];
    assert!(check(&f, &Baseline::default()).is_empty());
}

#[test]
fn a_file_one_over_the_cap_fails() {
    let f = [file(RS, lines(MAX_LINES + 1))];
    assert_eq!(
        check(&f, &Baseline::default()),
        vec![Finding::OverCap {
            file: RS.to_string(),
            lines: MAX_LINES + 1,
        }]
    );
}

// --- the baseline only shrinks -----------------------------------------------

#[test]
fn a_baselined_file_that_grew_fails() {
    let f = [file(RS, lines(601))];
    assert_eq!(
        check(&f, &baseline_of(&[(RS, 600)], &[])),
        vec![Finding::Grew {
            file: RS.to_string(),
            lines: 601,
            baseline: 600,
        }]
    );
}

#[test]
fn a_baselined_file_at_its_baseline_passes() {
    let f = [file(RS, lines(600))];
    assert!(check(&f, &baseline_of(&[(RS, 600)], &[])).is_empty());
}

#[test]
fn a_baselined_file_that_shrank_fails_until_the_entry_is_lowered() {
    let f = [file(RS, lines(590))];
    assert_eq!(
        check(&f, &baseline_of(&[(RS, 600)], &[])),
        vec![Finding::Shrank {
            file: RS.to_string(),
            lines: 590,
            baseline: 600,
        }]
    );
}

#[test]
fn a_baselined_file_back_under_the_cap_is_stale() {
    let f = [file(RS, lines(400))];
    assert_eq!(
        check(&f, &baseline_of(&[(RS, 600)], &[])),
        vec![Finding::Stale {
            file: RS.to_string()
        }]
    );
}

#[test]
fn a_baselined_file_that_no_longer_exists_is_stale() {
    assert_eq!(
        check(&[], &baseline_of(&[(RS, 600)], &[])),
        vec![Finding::Stale {
            file: RS.to_string()
        }]
    );
}

// --- scope --------------------------------------------------------------------

#[test]
fn hand_written_sources_are_in_scope() {
    for p in [
        "crates/api/src/lib.rs",
        "crates/ui/web/src/routes/index.tsx",
        "crates/ui/web/src/lib/format.ts",
        "crates/ui/web/src/styles.css",
    ] {
        assert!(in_scope(p), "{p} should be in scope");
    }
}

#[test]
fn generated_and_foreign_files_are_out_of_scope() {
    for p in [
        "crates/ui/web/src/api/types/X.ts",
        "crates/ui/web/src/routeTree.gen.ts",
        "crates/cli/src/snapshots/foo.snap",
        "crates/ui/web/package.json",
        "deploy/helm/kopiur/foo.rs",
        "docs/src/foo.ts",
    ] {
        assert!(!in_scope(p), "{p} should be out of scope");
    }
}

#[test]
fn an_exempt_file_over_the_cap_is_ignored() {
    let f = [file("crates/ui/web/src/routeTree.gen.ts", lines(2000))];
    assert!(check(&f, &Baseline::default()).is_empty());
}

// --- inline test modules ------------------------------------------------------

#[test]
fn an_inline_test_module_is_found() {
    let src = "fn a() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";
    assert_eq!(inline_test_modules(RS, src), vec![3]);
}

#[test]
fn an_inline_test_module_behind_more_attributes_is_found() {
    let src = "#[cfg(test)]\n#[allow(clippy::unwrap_used)]\npub(crate) mod helpers {\n}\n";
    assert_eq!(inline_test_modules(RS, src), vec![1]);
}

#[test]
fn a_test_module_declaration_is_not_inline() {
    let src = "fn a() {}\n\n#[cfg(test)]\nmod tests;\n";
    assert!(inline_test_modules(RS, src).is_empty());
}

#[test]
fn cfg_test_inside_a_string_or_doc_comment_is_not_inline() {
    let src = "/// ```\n/// #[cfg(test)]\n/// mod tests {}\n/// ```\n\
               const S: &str = \"#[cfg(test)]\nmod tests {}\";\n";
    assert!(inline_test_modules(RS, src).is_empty());
}

#[test]
fn a_quote_char_literal_does_not_hide_a_later_inline_module() {
    let src =
        "fn f(s: &str) { s.split_once('\"'); s.find('\\\"'); }\n#[cfg(test)]\nmod tests {\n}\n";
    assert_eq!(inline_test_modules(RS, src), vec![2]);
}

#[test]
fn a_cfg_test_item_that_is_not_a_module_is_not_inline() {
    let src = "#[cfg(test)]\nfn helper() {}\n#[cfg(test)]\nuse std::fmt;\n";
    assert!(inline_test_modules(RS, src).is_empty());
}

#[test]
fn inline_tests_are_only_charged_in_crate_src_non_test_files() {
    let src = "#[cfg(test)]\nmod tests {\n}\n";
    for p in [
        "crates/e2e/tests/scenario.rs",
        "crates/api/src/foo/tests.rs",
        "crates/api/src/foo/tests/fixture.rs",
        "crates/ui/web/src/a.ts",
    ] {
        assert!(inline_test_modules(p, src).is_empty(), "{p} is not charged");
    }
}

#[test]
fn an_unbaselined_inline_test_module_fails() {
    let f = [file(RS, "#[cfg(test)]\nmod tests {\n}\n".to_string())];
    assert_eq!(
        check(&f, &Baseline::default()),
        vec![Finding::InlineTests {
            file: RS.to_string(),
            line: 1,
        }]
    );
}

#[test]
fn a_baselined_inline_test_file_passes() {
    let f = [file(RS, "#[cfg(test)]\nmod tests {\n}\n".to_string())];
    assert!(check(&f, &baseline_of(&[], &[RS])).is_empty());
}

#[test]
fn a_baselined_inline_test_file_whose_module_moved_out_is_stale() {
    let f = [file(RS, "#[cfg(test)]\nmod tests;\n".to_string())];
    assert_eq!(
        check(&f, &baseline_of(&[], &[RS])),
        vec![Finding::StaleInlineTests {
            file: RS.to_string()
        }]
    );
}

// --- --fix only ever tightens ---------------------------------------------------

#[test]
fn fix_lowers_and_removes_but_never_raises_or_adds() {
    let grown = "crates/a/src/grown.rs";
    let shrank = "crates/a/src/shrank.rs";
    let gone = "crates/a/src/gone.rs";
    let fresh = "crates/a/src/fresh.rs";
    let moved = "crates/a/src/moved.rs";
    let f = [
        file(grown, lines(700)),
        file(shrank, lines(550)),
        file(fresh, lines(900)),
        file(moved, "#[cfg(test)]\nmod tests;\n".to_string()),
    ];
    let mut b = baseline_of(&[(grown, 600), (shrank, 600), (gone, 600)], &[moved]);
    b.fix(&check(&f, &b));
    assert_eq!(b, baseline_of(&[(grown, 600), (shrank, 550)], &[]));
}

#[test]
fn a_baseline_round_trips_through_its_rendered_yaml() {
    let b = baseline_of(&[(RS, 600), ("crates/ui/web/src/a.tsx", 501)], &[RS]);
    assert_eq!(Baseline::parse(&b.render()).unwrap(), b);
}

#[test]
fn an_empty_baseline_round_trips() {
    let b = Baseline::default();
    assert_eq!(Baseline::parse(&b.render()).unwrap(), b);
}
