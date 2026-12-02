//! The comment/string scrubber, split out of [`super`] to keep it readable.
//! [`scrub`]/[`scrub_lines`] are re-exported from there; see its module docs
//! for why the two modes exist.

use super::{Lines, Trivia, trivia};

/// Remove comments and string literals from Rust source, so a name that appears
/// only in a doc comment or an error message is not mistaken for code.
///
/// This is deliberately a character scanner rather than a parser: it must never
/// fail on valid source, and over-removal only makes the callers more
/// conservative.
///
/// ```
/// use xtask::scan::scrub;
/// assert_eq!(scrub("let a = 1; // pvc_selector"), "let a = 1; ");
/// assert!(!scrub(r#"err("pvc_selector missing")"#).contains("pvc_selector"));
/// ```
pub fn scrub(src: &str) -> String {
    scrub_mode(src, Lines::Collapse)
}

/// [`scrub`], but every removed span keeps the newlines it contained, so 1-based
/// line numbers over the result still name the right source line.
///
/// ```
/// use xtask::scan::scrub_lines;
/// let out = scrub_lines("a();\n/* two\nline */\nb();\n");
/// assert_eq!(out.lines().count(), 4);
/// assert!(out.lines().nth(3).unwrap().contains("b()"));
/// ```
pub fn scrub_lines(src: &str) -> String {
    scrub_mode(src, Lines::Preserve)
}

/// The scrubber both [`scrub`] and [`scrub_lines`] are named modes of.
///
/// Handles line comments (`//`, `///`, `//!`), nesting-aware block comments,
/// raw strings (`r"…"`, `r#"…"#`, …) and normal strings with escapes. Char
/// literals are copied through verbatim — they carry no identifiers worth
/// removing — but are recognized, so `'"'` does not open a string. A lifetime
/// (`'a`) is not a literal and falls through unchanged. Recognition is the
/// shared [`trivia`] scanner, so this and [`super::cfg_test_item_end`] can
/// never disagree about where a literal ends.
pub fn scrub_mode(src: &str, lines: Lines) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    // Start of the pending run of plain code. `trivia` only starts at an ASCII
    // byte and only ends just past one (or at the end), so every slice below
    // is on a char boundary.
    let mut plain = 0;
    let mut i = 0;
    while i < b.len() {
        let Some((kind, end)) = trivia(b, i) else {
            i += 1;
            continue;
        };
        out.push_str(&src[plain..i]);
        match kind {
            Trivia::Char => out.push_str(&src[i..end]),
            // The terminating newline is left in place, so a line comment
            // never costs a line either way — and emits no filler.
            Trivia::LineComment => {}
            Trivia::BlockComment | Trivia::RawStr | Trivia::Str => {
                out.push_str(&lines.filler(&src[i..end]));
            }
        }
        plain = end;
        i = end;
    }
    out.push_str(&src[plain..]);
    out
}
