//! Rule B: wildcard arms in a `match` over a phase enum.

use super::allowlist::normalize_ws;
use super::text::{balanced, char_lit_end, mentions_enum, word_at, word_before};

// --- Rule B: wildcard arms -------------------------------------------------

/// One `match` block located in scrubbed source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchBlock {
    /// Char index of the `match` keyword.
    pub at: usize,
    /// Char index of the first char of the body (just past the block's `{`).
    pub body_at: usize,
    /// The scrutinee text between `match` and the block's `{`, normalized.
    pub scrutinee: String,
    /// The block body, `{`/`}` exclusive.
    pub body: String,
}

/// Every `match … { … }` block in `text`, innermost first.
///
/// "Innermost first" is by body length ascending, which is the same order for
/// any actual nesting and is deterministic for siblings. It matters because
/// [`mask_nested`] then hides each block's inner brace groups, so an outer match
/// is judged only on its own arms.
pub fn match_blocks(text: &str) -> Vec<MatchBlock> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if !word_at(&c, i, "match") {
            i += 1;
            continue;
        }
        // Scan to the block's `{`: the first one not inside a `(`/`[` group, so
        // a closure or an index expression in the scrutinee does not fool it.
        let mut j = i + 5;
        let mut depth = 0i32;
        let mut open = None;
        while j < c.len() {
            if let Some(end) = char_lit_end(&c, j) {
                j = end + 1;
                continue;
            }
            match c[j] {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                '{' if depth == 0 => {
                    open = Some(j);
                    break;
                }
                ';' if depth == 0 => break,
                _ => {}
            }
            j += 1;
        }
        let Some(open) = open else {
            i += 1;
            continue;
        };
        let Some(end) = balanced(&c, open, '{', '}') else {
            i += 1;
            continue;
        };
        out.push(MatchBlock {
            at: i,
            body_at: open + 1,
            scrutinee: normalize_ws(&c[i + 5..open].iter().collect::<String>()),
            body: c[open + 1..end - 1].iter().collect::<String>(),
        });
        i += 5;
    }
    out.sort_by_key(|b| (b.body.len(), b.at));
    out
}

/// The marker a masked nested brace group is replaced with. Cannot occur in
/// source, so it is unambiguous as an arm boundary.
pub const MASK: char = '\u{1}';

/// Replace every brace group nested inside `body` with [`MASK`], leaving only
/// the match's own arm patterns, guards and brace-less arm bodies.
///
/// This is what makes nesting work without any ordering logic: an inner
/// `match`'s arms live inside *its* `{…}`, which is a brace group at this
/// block's own level, so it is masked out here and judged on its own pass.
///
/// ```
/// use xtask::phases::{mask_nested, MASK};
/// let masked = mask_nested("A::X => { match y { _ => 1 } }, A::Y => 2,");
/// assert!(!masked.contains("_ =>"));
/// assert!(masked.contains(MASK));
/// assert!(masked.contains("A::Y => 2"));
/// ```
pub fn mask_nested(body: &str) -> String {
    let c: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < c.len() {
        if let Some(end) = char_lit_end(&c, i) {
            out.extend(&c[i..=end]);
            i = end + 1;
            continue;
        }
        if c[i] == '{' {
            match balanced(&c, i, '{', '}') {
                Some(end) => {
                    out.push(MASK);
                    // Keep the group's newlines so line numbers still hold.
                    out.extend(c[i..end].iter().filter(|ch| **ch == '\n'));
                    i = end;
                    continue;
                }
                None => break,
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// Every **wildcard arm head** in a masked block body, as `(char index within
/// the masked body, head text)`.
///
/// An arm alternative begins at the start of the body, after a top-level `,`,
/// after a masked brace-bodied arm ([`MASK`]), or after an or-pattern `|`.
/// Requiring that position is what separates a wildcard *arm* from a `_` used as
/// a binding, a tuple hole (`(a, _)`) or a numeric separator.
///
/// An alternative counts as a wildcard when
/// [`pattern_is_wildcard_shape`] accepts it **and** it names no phase enum —
/// see that function for why both halves are needed. The `enums` list is
/// therefore load-bearing here, not just at the block level.
///
/// ```
/// use xtask::phases::wildcard_arm_heads;
/// let e = ["SnapshotPhase"];
/// assert_eq!(wildcard_arm_heads("A::X => 1, _ => 2,", &e).len(), 1);
/// // The `Option<&Phase>` shape every phase in this repo is matched through.
/// assert_eq!(wildcard_arm_heads("Some(SnapshotPhase::Failed) => 1, Some(_) => 2,", &e).len(), 1);
/// // A binding hole inside a NAMED variant is not a wildcard.
/// assert_eq!(wildcard_arm_heads("SnapshotPhase::Unknown(_) => 1, A::Y => 2,", &e).len(), 0);
/// assert_eq!(wildcard_arm_heads("_ if n > 3 => 1, A::Y => 2,", &e).len(), 1);
/// ```
pub fn wildcard_arm_heads(masked_body: &str, enums: &[&str]) -> Vec<(usize, String)> {
    let c: Vec<char> = masked_body.chars().collect();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut arm_start = true;
    let mut i = 0;
    while i < c.len() {
        if let Some(end) = char_lit_end(&c, i) {
            arm_start = false;
            i = end + 1;
            continue;
        }
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if arm_start
            && depth == 0
            && !word_before(&c, i)
            && let Some((pat_end, arrow_end)) = alternative_span(&c, i)
            && is_wildcard_alternative(&c[i..pat_end], enums)
        {
            out.push((i, normalize_ws(&c[i..arrow_end].iter().collect::<String>())));
            // Skip past the arrow: nothing inside this head can start another
            // alternative.
            arm_start = false;
            i = arrow_end;
            continue;
        }
        match ch {
            '(' | '[' => {
                depth += 1;
                arm_start = false;
            }
            ')' | ']' => {
                depth -= 1;
                arm_start = false;
            }
            ',' if depth == 0 => arm_start = true,
            MASK => arm_start = true,
            '|' if depth == 0 => arm_start = true,
            _ => arm_start = false,
        }
        i += 1;
    }
    out
}

/// Whether one arm alternative is a catch-all: [`pattern_is_wildcard_shape`]
/// accepts it AND it names no phase enum. Both halves are needed — see
/// `pattern_is_wildcard_shape` for which direction each one guards.
fn is_wildcard_alternative(pat: &[char], enums: &[&str]) -> bool {
    let pat: String = pat.iter().collect();
    pattern_is_wildcard_shape(&pat) && !mentions_enum(&pat, enums)
}

/// For an arm alternative starting at `i`, `(end of its pattern, end of the
/// arm's `=>`)`.
///
/// The pattern ends at the alternative's own boundary — a depth-0 `|`, the start
/// of an `if` guard, or the `=>` itself — while the arrow is the *arm's*, which
/// may be several alternatives further on. Returns `None` if this is not an arm
/// head at all (no `=>` before the next depth-0 `,`).
fn alternative_span(c: &[char], i: usize) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut j = i;
    let mut pat_end = None;
    while j < c.len() {
        if let Some(end) = char_lit_end(c, j) {
            j = end + 1;
            continue;
        }
        match c[j] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            MASK => return None,
            ',' if depth == 0 => return None,
            '|' if depth == 0 => pat_end = pat_end.or(Some(j)),
            '=' if depth == 0 && c.get(j + 1) == Some(&'>') => {
                return Some((pat_end.unwrap_or(j), j + 2));
            }
            _ if depth == 0 && word_at(c, j, "if") && pat_end.is_none() => pat_end = Some(j),
            _ => {}
        }
        j += 1;
    }
    None
}

/// Whether a match-arm pattern is *shaped* like a wildcard: a bare `_`, or a `_`
/// that is the sole content of single-depth wrappers — `Some(_)`, `Ok(_)`,
/// `&_`, `Some(&_)`, `ref _`.
///
/// Shape alone is not enough, and the caller must also check the pattern names
/// no phase enum. Both halves are load-bearing in opposite directions:
///
/// * without the shape rule, `Some(_)` slips through — and since **every** phase
///   in this repo is read as `Option<&Phase>`, `Some(_)` is the most natural way
///   to write the next #351, not `_`;
/// * without the enum check, `SnapshotPhase::Unknown(_)` would be charged, and
///   that is a named variant with a binding hole, not a catch-all — flagging it
///   would make the rule fire on correct exhaustive code.
///
/// ```
/// use xtask::phases::pattern_is_wildcard_shape;
/// assert!(pattern_is_wildcard_shape("_"));
/// assert!(pattern_is_wildcard_shape("Some(_)"));
/// assert!(pattern_is_wildcard_shape("Some( & _ )"));
/// assert!(pattern_is_wildcard_shape("&_"));
/// // A tuple has no single sole payload…
/// assert!(!pattern_is_wildcard_shape("(_, _)"));
/// // …and a named payload is not a hole.
/// assert!(!pattern_is_wildcard_shape("Some(A::B)"));
/// assert!(!pattern_is_wildcard_shape("None"));
/// ```
pub fn pattern_is_wildcard_shape(pat: &str) -> bool {
    let p = pat.trim();
    let p = p
        .strip_prefix("ref ")
        .or_else(|| p.strip_prefix("&mut "))
        .or_else(|| p.strip_prefix('&'))
        .unwrap_or(p)
        .trim();
    if p == "_" {
        return true;
    }
    // `PATH ( INNER )`, where the parens span the whole remainder. A tuple
    // pattern has an empty PATH and is rejected here, which is what keeps
    // `(_, _)` and `(SnapshotPhase::Failed, _)` from being charged.
    let Some(open) = p.find('(') else {
        return false;
    };
    if !p.ends_with(')') || open == 0 {
        return false;
    }
    let path = &p[..open];
    if !path
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
    {
        return false;
    }
    let inner = &p[open + 1..p.len() - 1];
    // Exactly one payload: a comma at depth 0 means a tuple variant, whose holes
    // are positional and not a catch-all.
    let mut depth = 0i32;
    for ch in inner.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => return false,
            _ => {}
        }
    }
    pattern_is_wildcard_shape(inner)
}
