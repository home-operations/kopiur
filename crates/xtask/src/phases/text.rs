//! Text primitives shared by every rule: enum-path detection, line numbers,
//! char-literal skipping, bracket balancing, word boundaries.

use crate::scan::{Boundary, find_bounded};

// --- text primitives -------------------------------------------------------

/// Whether `text` names any of `enums` as a *path* (`SnapshotPhase::…`).
///
/// The trailing `::` is load-bearing: it is what makes this a use of a variant
/// rather than a mention of the type, so `phase: Option<SnapshotPhase>` does not
/// count. The leading boundary rejects `MySnapshotPhase::` while accepting a
/// qualified `kopiur_api::SnapshotPhase::`.
///
/// ```
/// use xtask::phases::mentions_enum;
/// let e = ["SnapshotPhase"];
/// assert!(mentions_enum("kopiur_api::SnapshotPhase::Failed", &e));
/// assert!(!mentions_enum("p: Option<SnapshotPhase>", &e));
/// assert!(!mentions_enum("MySnapshotPhase::Failed", &e));
/// ```
pub fn mentions_enum(text: &str, enums: &[&str]) -> bool {
    enums
        .iter()
        .any(|e| find_bounded(text, &format!("{e}::"), Boundary::Leading))
}

/// The 1-based line of char index `at` within `chars`.
pub(super) fn line_of(chars: &[char], at: usize) -> usize {
    1 + chars[..at.min(chars.len())]
        .iter()
        .filter(|c| **c == '\n')
        .count()
}

/// If a `'` at `i` opens a **char literal**, the index of its closing `'`.
///
/// A lifetime (`'a`, `'static`) returns `None`, which is the case that matters:
/// treating `'a` as a literal would swallow the rest of the line. Bounded so a
/// stray quote cannot run away.
pub(super) fn char_lit_end(c: &[char], i: usize) -> Option<usize> {
    if c.get(i) != Some(&'\'') {
        return None;
    }
    if c.get(i + 1) == Some(&'\\') {
        // `'\n'`, `'\''`, `'\u{1F600}'` — bounded scan for the close.
        //
        // The scan starts at `i + 3`, not `i + 2`, and that is what makes the
        // escaped quote `'\''` work: an escape body is at least one char and
        // begins at `i + 2`, so the terminator can never be there — but for
        // `'\''` the body IS a quote, and a scan from `i + 2` would stop on it
        // and report the literal one char short, leaving the real terminator to
        // be re-read as the start of a fresh literal.
        return (i + 3..=(i + 12).min(c.len().saturating_sub(1)))
            .find(|&j| c.get(j) == Some(&'\''));
    }
    (c.get(i + 2) == Some(&'\'')).then_some(i + 2)
}

/// Index just past the balanced group opened by `c[open] == o`.
///
/// Char literals are stepped over, so `matches!(x, Sep(')'))` still balances.
/// Comments and strings are assumed already removed by [`scan::scrub`](crate::scan::scrub).
///
/// ```
/// use xtask::phases::balanced;
/// let c: Vec<char> = "f(a, g(b))tail".chars().collect();
/// assert_eq!(balanced(&c, 1, '(', ')'), Some(10));
/// ```
pub fn balanced(c: &[char], open: usize, o: char, cl: char) -> Option<usize> {
    if c.get(open) != Some(&o) {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open;
    while i < c.len() {
        if let Some(end) = char_lit_end(c, i) {
            i = end + 1;
            continue;
        }
        if c[i] == o {
            depth += 1;
        } else if c[i] == cl {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Whether the char before `at` (if any) can end an identifier.
pub(super) fn word_before(c: &[char], at: usize) -> bool {
    at > 0 && (c[at - 1].is_alphanumeric() || c[at - 1] == '_')
}

/// Whether `c[at..]` starts with `word` as a whole word.
pub(super) fn word_at(c: &[char], at: usize, word: &str) -> bool {
    let w: Vec<char> = word.chars().collect();
    if at + w.len() > c.len() || c[at..at + w.len()] != w[..] {
        return false;
    }
    let after_ok = c
        .get(at + w.len())
        .is_none_or(|n| !(n.is_alphanumeric() || *n == '_'));
    after_ok && !word_before(c, at)
}
