//! Detecting inline `#[cfg(test)] mod x { … }` bodies.
//!
//! The repo convention is that a module's tests live in their own file
//! (`#[cfg(test)] mod tests;` → `foo/tests.rs`). An inline body keeps the test
//! code inside the production file, so it counts against that file's length
//! and buries the code a reader came for. This half of the ratchet charges
//! every inline body that is not on the baseline's `inline_tests:` list.

use crate::scan;

/// The attribute that opens a test-only item.
const CFG_TEST: &str = "#[cfg(test)]";

/// Whether `rel` is a production source file under some `crates/<name>/src/`,
/// i.e. a file the inline-test rule applies to.
///
/// Test files are excluded by the same conventions [`scan::sources`] uses:
/// `foo/tests.rs` is the out-of-line test module itself, and `src/**/tests/`
/// holds fixtures. Integration tests (`crates/<name>/tests/`) are outside
/// `src/` and so never charged.
fn charged(rel: &str) -> bool {
    let mut parts = rel.split('/');
    let (Some("crates"), Some(_crate), Some("src")) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let rest: Vec<&str> = parts.collect();
    let Some((name, dirs)) = rest.split_last() else {
        return false;
    };
    name.ends_with(".rs") && *name != "tests.rs" && !dirs.contains(&"tests")
}

/// The 1-based lines of every `#[cfg(test)]` that opens an inline module body
/// in `text`, or nothing when `rel` is not a production source file.
///
/// The source is scrubbed first ([`scan::scrub_lines`]), so the attribute
/// quoted in a doc comment or a string literal is not mistaken for code. Other
/// attributes and a visibility may sit between `#[cfg(test)]` and `mod`; a
/// `mod tests;` declaration, or a `#[cfg(test)]` on anything but a module, is
/// not a hit.
///
/// ```
/// use xtask::file_length::inline_test_modules;
/// let rel = "crates/api/src/lib.rs";
/// assert_eq!(inline_test_modules(rel, "#[cfg(test)]\nmod tests {\n}\n"), vec![1]);
/// assert!(inline_test_modules(rel, "#[cfg(test)]\nmod tests;\n").is_empty());
/// ```
pub fn inline_test_modules(rel: &str, text: &str) -> Vec<usize> {
    if !charged(rel) {
        return Vec::new();
    }
    let scrubbed = scan::scrub_lines(&mask_quote_chars(text));
    scrubbed
        .match_indices(CFG_TEST)
        .filter(|(at, _)| opens_inline_module(&scrubbed[at + CFG_TEST.len()..]))
        .map(|(at, _)| scrubbed[..at].matches('\n').count() + 1)
        .collect()
}

/// Blank out the char literals `'"'` and `'\"'` before scrubbing.
///
/// [`scan::scrub_lines`] has no notion of char literals, so it reads the quote
/// in `split_once('"')` as the start of a string and swallows source up to the
/// next `"` — inverting string parity for the rest of the file and hiding any
/// `#[cfg(test)]` after it (`crates/ops/src/browse/session.rs` was invisible
/// this way). Masking here, rather than in the shared scrubber, keeps
/// `scan::scrub` byte-identical for the wiring ratchet.
fn mask_quote_chars(text: &str) -> String {
    text.replace("'\\\"'", "' '").replace("'\"'", "' '")
}

/// Whether the item that follows an attribute is `[vis] mod <ident> {`.
fn opens_inline_module(after: &str) -> bool {
    let rest = skip_attributes(after);
    let rest = skip_visibility(rest);
    let Some(rest) = rest.strip_prefix("mod") else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) {
        return false;
    }
    let rest = rest.trim_start();
    let ident_len = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    ident_len > 0 && rest[ident_len..].trim_start().starts_with('{')
}

/// Skip leading whitespace and any further `#[…]` outer attributes.
fn skip_attributes(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        let Some(body) = s.strip_prefix("#[") else {
            return s;
        };
        let mut depth = 1usize;
        let mut end = None;
        for (i, c) in body.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        match end {
            Some(e) => s = &body[e..],
            // Unbalanced: not an attribute we can see past.
            None => return s,
        }
    }
}

/// Skip a `pub`, `pub(crate)`, `pub(super)` or `pub(in …)` visibility.
fn skip_visibility(s: &str) -> &str {
    let Some(rest) = s.strip_prefix("pub") else {
        return s;
    };
    let rest = rest.trim_start();
    match rest.strip_prefix('(') {
        Some(inner) => inner
            .find(')')
            .map_or(rest, |close| inner[close + 1..].trim_start()),
        None => rest,
    }
}
