//! Shared source-scanning primitives for the xtask ratchets.
//!
//! Both ratchets — [`crate::wiring`] (is this CRD field read by anyone?) and
//! [`crate::phases`] (is this phase branch exhaustive?) — answer their question
//! by reading the workspace's own `.rs` files as *text*. Neither parses Rust:
//! a parser is a dependency, a build-time cost, and a new way for the check to
//! fail on valid source. Text scanning can only ever be conservative, which is
//! the property both checks need.
//!
//! What lives here is the part they share:
//!
//! * [`scrub`] — remove comments and string/char-adjacent literals, so a name
//!   that appears only in a doc comment or an error message is not mistaken for
//!   code;
//! * [`strip_cfg_test`] — remove `#[cfg(test)]` items, so fixtures do not count;
//! * [`strip_use_stmts`] — remove imports, so a `use` is not mistaken for a use;
//! * [`sources`] — the crate-scoped `.rs` walker, excluding test files.
//!
//! # Line-preserving vs collapsing
//!
//! [`wiring`](crate::wiring) concatenates every consumer file into one corpus
//! and asks only "does this identifier appear anywhere", so it does not care
//! where the text came from and collapses each removed span to a single space.
//! [`phases`](crate::phases) reports a *file and line*, so it needs the removed
//! spans to keep their newlines. That is the only difference, and it is spelled
//! [`Lines`] rather than duplicated: [`scrub`]/[`strip_cfg_test`] are the
//! collapsing forms kept byte-identical to what `wiring` used before the
//! extraction, and [`scrub_lines`]/[`strip_cfg_test_lines`] are the
//! line-preserving forms.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::paths::workspace_root;

mod scrub;
pub use scrub::{scrub, scrub_lines, scrub_mode};

/// What a scrubber leaves behind where it removed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    /// Replace the removed span with a single space. Shortest output; 1-based
    /// line numbers computed over it are meaningless.
    Collapse,
    /// Replace the removed span with a space plus the newlines it contained, so
    /// every surviving character keeps its original **line** number. Columns
    /// are still not preserved.
    Preserve,
}

impl Lines {
    /// The replacement text for a removed span, given the span's own text: a
    /// single space, plus (in [`Lines::Preserve`]) the newlines it contained.
    fn filler(self, removed: &str) -> String {
        let mut s = String::with_capacity(1 + removed.len());
        s.push(' ');
        s.push_str(&self.newlines_only(removed));
        s
    }

    /// The newlines a removed span contained, and nothing else. Used where the
    /// collapsing form emits *no* filler at all (see [`strip_cfg_test_mode`]),
    /// so that mode stays byte-identical to what it replaced.
    fn newlines_only(self, removed: &str) -> String {
        match self {
            Lines::Collapse => String::new(),
            Lines::Preserve => removed.chars().filter(|c| *c == '\n').collect(),
        }
    }
}

/// Remove `#[cfg(test)]`-annotated items by brace matching, so fixtures do not
/// count as real code.
///
/// ```
/// use xtask::scan::strip_cfg_test;
/// let s = "fn real() { a(); }\n#[cfg(test)]\nmod tests { fn f() { pvc_selector(); } }\n";
/// assert!(!strip_cfg_test(s).contains("pvc_selector"));
/// assert!(strip_cfg_test(s).contains("real"));
/// ```
pub fn strip_cfg_test(src: &str) -> String {
    strip_cfg_test_mode(src, Lines::Collapse)
}

/// [`strip_cfg_test`], but the removed item's newlines are kept, so 1-based line
/// numbers over the result still name the right source line.
///
/// ```
/// use xtask::scan::strip_cfg_test_lines;
/// let s = "fn real() {}\n#[cfg(test)]\nmod tests {\n  fn f() {}\n}\nfn tail() {}\n";
/// let out = strip_cfg_test_lines(s);
/// assert!(!out.contains("mod tests"));
/// assert_eq!(out.lines().nth(5).unwrap().trim(), "fn tail() {}");
/// ```
pub fn strip_cfg_test_lines(src: &str) -> String {
    strip_cfg_test_mode(src, Lines::Preserve)
}

/// The stripper both [`strip_cfg_test`] and [`strip_cfg_test_lines`] are named
/// modes of.
///
/// A `#[cfg(test)]` item ends at the close of its brace body **or** at the `;`
/// that says it has no body — see [`cfg_test_item_end`]. Only a genuinely
/// unterminated marker drops the rest of the file, which can never do more than
/// make a caller more conservative.
pub fn strip_cfg_test_mode(src: &str, lines: Lines) -> String {
    const MARK: &str = "#[cfg(test)]";
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find(MARK) {
        out.push_str(&rest[..at]);
        let dropped_from = &rest[at..];
        let after = &rest[at + MARK.len()..];
        match cfg_test_item_end(after) {
            Some(e) => {
                out.push_str(&lines.newlines_only(&after[..e]));
                rest = &after[e..];
            }
            // Neither a body nor a `;` — not valid Rust. Drop the tail rather
            // than risk a runaway.
            None => {
                out.push_str(&lines.newlines_only(dropped_from));
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Where the `#[cfg(test)]` item starting at `after` (the text just past the
/// attribute) ends: one past its closing `}`, or one past the `;` of a
/// **body-less** item.
///
/// The `;` case is the bug this function exists for. The repo's dominant
/// convention is `#[cfg(test)]\nmod tests;` — a declaration with no body, whose
/// contents live in a separate `tests.rs` the walker already skips. Scanning to
/// "the next `{`" for one of those lands on *the next item's* body and deletes
/// everything in between: measured on `crates/controller/src/snapshot/mod.rs`
/// that silently removed lines 72–109, including all of `pub async fn reconcile`,
/// from the scan corpus. So the first `;` and the first `{` race, and whichever
/// comes first wins.
///
/// Depth-tracked over `(`/`[`, and blind to nothing: comments, string literals
/// and char literals are stepped over, so none of them can supply a `;`, a `{`
/// or a `}` that decides the item's extent. That matters in **both**
/// directions and this function runs before [`scrub`], so it cannot lean on it:
///
/// * `#[cfg(test)] fn f() -> [u8; 4] { … }` — a `;` inside a type must not win
///   the race, or the body leaks back into the corpus;
/// * `#[cfg(test)]\n// fixtures; see docs\nmod tests { … }` — a `;` inside a
///   *comment* must not win it either. That failure is silent
///   **over-inclusion**: the whole test module stays in the corpus and starts
///   counting as production code;
/// * `mod tests { let s = "}"; }` — a brace inside a literal must not close the
///   body early.
///
/// ```
/// use xtask::scan::cfg_test_item_end;
/// // Body-less declaration: ends at the `;`.
/// assert_eq!(cfg_test_item_end("\nmod tests;\nfn real() {}"), Some(11));
/// // With a body: ends at the matching close brace.
/// assert_eq!(cfg_test_item_end(" mod t { fn f() {} }"), Some(20));
/// // A `;` in a comment does not make a braced module look body-less.
/// assert_eq!(cfg_test_item_end(" // fixtures; see docs\nmod t { }"), Some(32));
/// ```
pub fn cfg_test_item_end(after: &str) -> Option<usize> {
    let b = after.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < b.len() {
        if let Some(next) = trivia_end(b, i) {
            i = next;
            continue;
        }
        match b[i] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b';' if depth == 0 => return Some(i + 1),
            b'{' if depth == 0 => return brace_group_end(b, i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// One past the `}` matching the `{` at `open`, skipping trivia.
fn brace_group_end(b: &[u8], open: usize) -> Option<usize> {
    let mut d = 0usize;
    let mut i = open;
    while i < b.len() {
        if let Some(next) = trivia_end(b, i) {
            i = next;
            continue;
        }
        match b[i] {
            b'{' => d += 1,
            b'}' => {
                d -= 1;
                if d == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The kind of comment or literal [`trivia`] recognized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trivia {
    /// `//`, `///`, `//!` — ends *at* the newline, which is left in place.
    LineComment,
    /// `/* … */`, nesting-aware like the language.
    BlockComment,
    /// `r"…"`, `r#"…"#`, …
    RawStr,
    /// `"…"` with escapes.
    Str,
    /// `'x'`, `'\n'`, `'\u{10FFFF}'` (and `b'x'` via its quote).
    Char,
}

/// If `b[i]` opens a comment or a literal, the index just past it.
fn trivia_end(b: &[u8], i: usize) -> Option<usize> {
    trivia(b, i).map(|(_, end)| end)
}

/// If `b[i]` opens a comment or a literal, its [`Trivia`] kind and the index
/// just past it — the one scanner both [`cfg_test_item_end`] and [`scrub`]
/// step over trivia with.
///
/// Every delimiter is ASCII, so scanning UTF-8 *bytes* is exact: an ASCII byte
/// never occurs inside a multi-byte sequence, and every returned end follows
/// an ASCII byte (or is `b.len()`), so it is always a char boundary. An
/// unescaped char literal's body is one *char*, measured by its UTF-8 width.
/// An unterminated comment or string runs to the end of the input.
///
/// ```
/// use xtask::scan::{trivia, Trivia};
/// assert_eq!(trivia(b"// c\nx", 0), Some((Trivia::LineComment, 4)));
/// assert_eq!(trivia(br#""a\"b" x"#, 0), Some((Trivia::Str, 6)));
/// assert_eq!(trivia(b"'a: loop", 0), None);
/// ```
pub fn trivia(b: &[u8], i: usize) -> Option<(Trivia, usize)> {
    match b[i] {
        b'/' if b.get(i + 1) == Some(&b'/') => Some((
            Trivia::LineComment,
            b[i..]
                .iter()
                .position(|c| *c == b'\n')
                .map_or(b.len(), |n| i + n),
        )),
        b'/' if b.get(i + 1) == Some(&b'*') => Some((Trivia::BlockComment, block_end(b, i))),
        b'r' => raw_str_end(b, i).map(|e| (Trivia::RawStr, e)),
        b'"' => {
            let mut j = i + 1;
            while j < b.len() {
                match b[j] {
                    b'\\' => j += 2,
                    b'"' => return Some((Trivia::Str, j + 1)),
                    _ => j += 1,
                }
            }
            Some((Trivia::Str, b.len()))
        }
        b'\'' => char_end(b, i).map(|e| (Trivia::Char, e)),
        _ => None,
    }
}

/// One past the `*/` closing the (nesting-aware) block comment at `i`.
fn block_end(b: &[u8], i: usize) -> usize {
    let mut depth = 1usize;
    let mut j = i + 2;
    while j < b.len() && depth > 0 {
        if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
            depth += 1;
            j += 2;
        } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
            depth -= 1;
            j += 2;
        } else {
            j += 1;
        }
    }
    j
}

/// One past the raw string opened by the `r` at `i`, or `None` when the `r`
/// is ordinary code (an identifier, or a raw identifier `r#type`).
fn raw_str_end(b: &[u8], i: usize) -> Option<usize> {
    let hashes = b[i + 1..].iter().take_while(|c| **c == b'#').count();
    if b.get(i + 1 + hashes) != Some(&b'"') {
        return None;
    }
    let mut j = i + 2 + hashes;
    while j < b.len() {
        if b[j] == b'"' && b[j + 1..].iter().take(hashes).all(|h| *h == b'#') {
            return Some(j + 1 + hashes);
        }
        j += 1;
    }
    Some(b.len())
}

/// One past the closing quote of the char literal opened at `i`, or `None`
/// for a lifetime (`'a`), whose closing quote is not where a literal's is.
///
/// (`b'…'` arrives here via its quote.) `'''` is accepted, ending at `i + 3`;
/// it is not valid Rust, so no compiling source can tell.
fn char_end(b: &[u8], i: usize) -> Option<usize> {
    let first = *b.get(i + 1)?;
    if first == b'\\' {
        // From `i + 3`, not `i + 2`: an escape body is at least one byte and
        // starts at `i + 2`, so the terminator is never there — and for
        // `'\''` / `b'\''` the body IS a quote, which a scan from `i + 2`
        // would mistake for the close, ending the literal one byte early and
        // re-reading its real terminator as a new one. Bounded at `i + 12`
        // inclusive; the longest escape, `'\u{10FFFF}'`, closes at `i + 11`.
        return (i + 3..=(i + 12).min(b.len().saturating_sub(1)))
            .find(|&j| b.get(j) == Some(&b'\''))
            .map(|j| j + 1);
    }
    let close = i + 1 + utf8_width(first);
    (b.get(close) == Some(&b'\'')).then_some(close + 1)
}

/// The byte length of the UTF-8 sequence led by `lead` (1 for ASCII, and for a
/// stray continuation byte).
fn utf8_width(lead: u8) -> usize {
    match lead {
        0xF0..=0xF7 => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

/// Which side(s) of a [`find_bounded`] match must sit on an identifier
/// boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    /// The char before the match must not continue an identifier.
    Leading,
    /// The char after the match must not continue an identifier.
    Trailing,
    /// Both.
    Both,
}

/// Whether `needle` occurs in `hay` with the requested identifier
/// [`Boundary`] — the one whole-word search behind `wiring::mentions`,
/// `wiring::mentions_variant` and `phases::mentions_enum`. An empty needle
/// never matches.
///
/// ```
/// use xtask::scan::{find_bounded, Boundary};
/// assert!(find_bounded("(X)", "X", Boundary::Both));
/// assert!(!find_bounded("a_X", "X", Boundary::Leading));
/// assert!(!find_bounded("X_b", "X", Boundary::Trailing));
/// ```
pub fn find_bounded(hay: &str, needle: &str, b: Boundary) -> bool {
    let Some(step) = needle.chars().next().map(char::len_utf8) else {
        return false;
    };
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let (lead, trail) = match b {
        Boundary::Leading => (true, false),
        Boundary::Trailing => (false, true),
        Boundary::Both => (true, true),
    };
    let mut from = 0;
    while let Some(rel) = hay[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before_ok = !lead || !hay[..start].chars().next_back().is_some_and(word);
        let after_ok = !trail || !hay[end..].chars().next().is_some_and(word);
        if before_ok && after_ok {
            return true;
        }
        from = start + step;
    }
    false
}

/// Remove `use ...;` statements (including multi-line brace groups).
///
/// An import is not a use: `use kopiur_api::GroupBy;` contains `::GroupBy` and
/// would otherwise read as dispatch on the type without anyone ever matching on
/// it. Stripping them keeps "wired" meaning "something acts on it".
///
/// ```
/// use xtask::scan::strip_use_stmts;
/// assert!(!strip_use_stmts("use kopiur_api::GroupBy;\nlet a = 1;").contains("GroupBy"));
/// assert!(strip_use_stmts("use a::B;\nmatch x { GroupBy::None => () }").contains("GroupBy::None"));
/// ```
pub fn strip_use_stmts(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    // Walk line by line; a `use` statement always starts one (after indentation
    // and an optional `pub `), and runs to the next `;` — which may be several
    // lines later for a brace group.
    let mut rest = src;
    while !rest.is_empty() {
        let line_end = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line = &rest[..line_end];
        let head = line.trim_start();
        let head = head.strip_prefix("pub ").unwrap_or(head);
        if head.starts_with("use ") {
            match rest.find(';') {
                Some(semi) => {
                    out.push('\n');
                    rest = &rest[semi + 1..];
                }
                // Unterminated (not valid Rust) — drop the tail rather than loop.
                None => break,
            }
        } else {
            out.push_str(line);
            rest = &rest[line_end..];
        }
    }
    out
}

// --- the source walker -----------------------------------------------------

/// Every `.rs` file under `crates/<crate>/src` for each named crate, paired with
/// its **raw** text — no scrubbing, so each caller applies the pipeline (and the
/// [`Lines`] mode) it needs.
///
/// Test code is excluded at the file level: a `tests/` directory and the repo's
/// `foo/tests.rs` convention (`#[cfg(test)] mod tests;`) are both skipped.
/// In-file `#[cfg(test)]` modules are the caller's job via [`strip_cfg_test`].
///
/// Paths are returned workspace-relative with `/` separators, so they are the
/// same strings a human types and an allowlist can key on. The order is the
/// sorted absolute-path order, which is stable across platforms and crates.
pub fn sources(crates: &[&str]) -> Result<Vec<(PathBuf, String)>> {
    let root = workspace_root();
    let mut paths = Vec::new();
    for c in crates {
        let dir = root.join("crates").join(c).join("src");
        if dir.is_dir() {
            collect_rs(&dir, &mut paths)?;
        }
    }
    paths.sort();
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        let raw =
            std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
        let rel = p.strip_prefix(&root).unwrap_or(&p).to_path_buf();
        out.push((rel, raw));
    }
    Ok(out)
}

/// Recursively collect `.rs` files, skipping the repo's test-code conventions.
fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            // `src/**/tests/` holds fixtures only.
            if p.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            collect_rs(&p, out)?;
        } else if p.extension().is_some_and(|x| x == "rs") {
            // `foo/tests.rs` is the repo's `#[cfg(test)] mod tests;` file.
            if p.file_stem().is_some_and(|n| n == "tests") {
                continue;
            }
            out.push(p);
        }
    }
    Ok(())
}

/// A workspace-relative path as the slash-separated string an allowlist keys on.
///
/// ```
/// use std::path::PathBuf;
/// use xtask::scan::rel_display;
/// assert_eq!(rel_display(&PathBuf::from("crates/cli/src/main.rs")), "crates/cli/src/main.rs");
/// ```
pub fn rel_display(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests;
