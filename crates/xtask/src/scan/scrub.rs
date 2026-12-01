//! The comment/string scrubber, split out of [`super`] to keep it readable.
//! [`scrub`]/[`scrub_lines`] are re-exported from there; see its module docs
//! for why the two modes exist.

use super::Lines;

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
/// removing — but are recognized, so `'"'` does not open a string.
pub fn scrub_mode(src: &str, lines: Lines) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // Char literal (`'x'`, `'\n'`, `'\u{1F600}'`, and `b'x'` via its `'`).
        // Copied verbatim, so output only differs from the old scrubber where
        // the char was a `"` it used to misread as a string opener. A lifetime
        // (`'a`) has no closing quote in reach and falls through unchanged.
        if c == '\'' {
            if let Some(end) = char_literal_end(&b, i) {
                out.extend(&b[i..end]);
                i = end;
                continue;
            }
        }
        // Line comment (covers `//`, `///` and `//!`). The terminating newline
        // is left in place, so a line comment never costs a line either way.
        if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment, nesting-aware (Rust allows nesting).
        if c == '/' && b.get(i + 1) == Some(&'*') {
            let start = i;
            let mut depth = 1;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i] == '/' && b.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '*' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push_str(&lines.filler(&b[start..i].iter().collect::<String>()));
            continue;
        }
        // Raw string: r"..." / r#"..."# / r##"..."##
        if c == 'r' {
            let start = i;
            let mut hashes = 0;
            let mut j = i + 1;
            while b.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) == Some(&'"') {
                j += 1;
                loop {
                    if j >= b.len() {
                        break;
                    }
                    if b[j] == '"' && b[j + 1..].iter().take(hashes).all(|h| *h == '#') {
                        j += 1 + hashes;
                        break;
                    }
                    j += 1;
                }
                out.push_str(&lines.filler(&b[start..j].iter().collect::<String>()));
                i = j;
                continue;
            }
        }
        // Normal string literal.
        if c == '"' {
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == '\\' {
                    i += 2;
                    continue;
                }
                if b[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&lines.filler(&b[start..i.min(b.len())].iter().collect::<String>()));
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// If `b[at]` (a `'`) opens a char literal, the index just past its closing
/// `'`. An escaped literal (`'\\…'`) may run up to `'\\u{10FFFF}'`, ten chars
/// in; an unescaped one is exactly one char between the quotes.
fn char_literal_end(b: &[char], at: usize) -> Option<usize> {
    match b.get(at + 1)? {
        '\\' => (at + 3..(at + 12).min(b.len()))
            .find(|&j| b[j] == '\'')
            .map(|j| j + 1),
        '\'' => None,
        _ => (b.get(at + 2) == Some(&'\'')).then_some(at + 3),
    }
}
