//! Unit tests for the file-length and inline-test check.
//!
//! [`check`] is pure over `(path, text)` pairs, so every verdict is testable
//! without touching disk. Both directions of wrong matter: a **miss** (a file
//! over the cap, an inline test module) is the check silently
//! not working; a **false hit** (an exempt file, a `mod tests;` declaration, a
//! `#[cfg(test)]` inside a string) makes the gate unusable.

use super::*;

/// A file of exactly `n` lines, as `wc -l` counts them.
fn lines(n: usize) -> String {
    "x\n".repeat(n)
}

fn file(path: &str, text: String) -> (String, String) {
    (path.to_string(), text)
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
    assert!(check(&f).is_empty());
}

#[test]
fn a_file_one_over_the_cap_fails() {
    let f = [file(RS, lines(MAX_LINES + 1))];
    assert_eq!(
        check(&f),
        vec![Finding::OverCap {
            file: RS.to_string(),
            lines: MAX_LINES + 1,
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
    assert!(check(&f).is_empty());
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
fn an_inline_test_module_fails() {
    let f = [file(RS, "#[cfg(test)]\nmod tests {\n}\n".to_string())];
    assert_eq!(
        check(&f),
        vec![Finding::InlineTests {
            file: RS.to_string(),
            line: 1,
        }]
    );
}

#[test]
fn a_test_module_declaration_passes() {
    let f = [file(RS, "#[cfg(test)]\nmod tests;\n".to_string())];
    assert!(check(&f).is_empty());
}

#[test]
fn an_over_cap_file_with_inline_tests_reports_both_sorted() {
    let mut text = "#[cfg(test)]\nmod tests {\n}\n".to_string();
    text.push_str(&lines(MAX_LINES));
    let other = "crates/api/src/a.rs";
    let f = [file(RS, text), file(other, lines(MAX_LINES + 1))];
    assert_eq!(
        check(&f),
        vec![
            Finding::OverCap {
                file: other.to_string(),
                lines: MAX_LINES + 1,
            },
            Finding::OverCap {
                file: RS.to_string(),
                lines: MAX_LINES + 3,
            },
            Finding::InlineTests {
                file: RS.to_string(),
                line: 1,
            },
        ]
    );
}
