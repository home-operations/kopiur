//! The single-construct probes: Rule A (`matches!`), Rule E (`if let` /
//! `while let`), Rule D (`==` / `!=` compares) and Rule C (controller-side
//! condition consts).

use super::allowlist::normalize_ws;
use super::text::{balanced, char_lit_end, word_at};

// --- Rule A: `matches!` ----------------------------------------------------

/// Every `matches!` invocation in `text`, as `(char index, full text)`.
///
/// The argument list is extracted by balanced delimiters rather than by scanning
/// to the next closer, which is what makes a nested call — or, before scrubbing,
/// the `sweep.rs` case of a `// …)` comment sitting inside the arguments — parse
/// the same as a flat one.
///
/// All three macro-call delimiters are recognized. `matches![…]` and
/// `matches!{…}` are rarer but identical to the compiler, so a rule that only
/// knew `(` could be sidestepped by a formatting choice.
///
/// ```
/// use xtask::phases::matches_calls;
/// let hits = matches_calls("if matches!(p, Some(A::B(_))) { }");
/// assert_eq!(hits.len(), 1);
/// assert_eq!(hits[0].1, "matches!(p, Some(A::B(_)))");
/// assert_eq!(matches_calls("matches![p, A::B]")[0].1, "matches![p, A::B]");
/// assert_eq!(matches_calls("matches!{p, A::B}")[0].1, "matches!{p, A::B}");
/// ```
pub fn matches_calls(text: &str) -> Vec<(usize, String)> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if word_at(&c, i, "matches") && c.get(i + 7) == Some(&'!') {
            // A qualified `std::matches!` is still the same macro; only a
            // preceding identifier char (`x.matches!`) would not be.
            let mut j = i + 8;
            while c.get(j).is_some_and(|ch| ch.is_whitespace()) {
                j += 1;
            }
            let delims = [('(', ')'), ('[', ']'), ('{', '}')];
            if let Some(end) = delims.iter().find_map(|(o, cl)| balanced(&c, j, *o, *cl)) {
                out.push((i, c[i..end].iter().collect::<String>()));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

// --- Rule E: `if let` / `while let` single-variant probes -------------------

/// Every `let` binding whose **pattern** names something, as
/// `(char index of the `let`, pattern text, full head text through the `=`)`.
///
/// This is the `if let` sibling of Rule A. `if let SnapshotPhase::Unknown(raw) =
/// p` asks exactly the question `matches!` asks and is exactly as
/// non-exhaustive, but it contains no `matches!`, no `match` block and no `==`,
/// so Rules A/B/D are all blind to it.
///
/// Plain `let` bindings are scanned too rather than only `if let`/`while let`,
/// because `let … else` is the third spelling of the same probe and an
/// irrefutable `let` cannot name an enum variant in its pattern anyway — so the
/// wider net costs nothing.
///
/// ```
/// use xtask::phases::let_patterns;
/// let hits = let_patterns("if let Some(P::Unknown(r)) = phase { }");
/// assert_eq!(hits.len(), 1);
/// assert_eq!(hits[0].1, "Some(P::Unknown(r))");
/// assert_eq!(hits[0].2, "if let Some(P::Unknown(r)) =");
/// // A line break between `if` and `let` must not lose the `if `.
/// assert_eq!(let_patterns("if\n    let Some(P::X) = p {}")[0].2, "if let Some(P::X) =");
/// // An ordinary binding names nothing in its pattern.
/// assert_eq!(let_patterns("let x = P::Failed;")[0].1, "x");
/// ```
pub fn let_patterns(text: &str) -> Vec<(usize, String, String)> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if !word_at(&c, i, "let") {
            i += 1;
            continue;
        }
        let mut j = i + 3;
        let mut depth = 0i32;
        let mut eq = None;
        while j < c.len() {
            if let Some(end) = char_lit_end(&c, j) {
                j = end + 1;
                continue;
            }
            match c[j] {
                // `{` is tracked because a struct pattern has one.
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                ';' if depth == 0 => break,
                '=' if depth == 0
                    && c.get(j + 1) != Some(&'=')
                    && c.get(j + 1) != Some(&'>')
                    && !matches!(c.get(j.wrapping_sub(1)), Some('=' | '!' | '<' | '>')) =>
                {
                    eq = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let Some(eq) = eq else {
            i += 3;
            continue;
        };
        // `if let` / `while let` prefix, so the head reads the way it was
        // written. The keyword is found by skipping back over whitespace rather
        // than by a fixed offset, so a rustfmt line break between `if` and `let`
        // does not silently drop the `if ` from the snippet — and with it the
        // allowlist key.
        let mut k = i;
        while k > 0 && c[k - 1].is_whitespace() {
            k -= 1;
        }
        let prefix = ["if", "while"]
            .iter()
            .find(|kw| k >= kw.len() && word_at(&c, k - kw.len(), kw))
            .map(|kw| format!("{kw} "))
            .unwrap_or_default();
        let pattern = normalize_ws(&c[i + 3..eq].iter().collect::<String>());
        out.push((
            i,
            pattern.clone(),
            normalize_ws(&format!("{prefix}let {pattern} =")),
        ));
        i = eq;
    }
    out
}

// --- Rule D: `==` / `!=` compares ------------------------------------------

/// Every `==` / `!=` comparison in `text`, as `(char index of the operator,
/// left operand, operator, right operand)`.
///
/// Operands are extracted by *balanced* backward/forward scans rather than by
/// taking the line, which is what makes the snippet reflow-proof: rustfmt
/// breaking `repo.status.as_ref()\n  .and_then(…)\n  != Some(&P::Degraded)`
/// across three lines yields the same key as the one-line form.
///
/// ```
/// use xtask::phases::compares;
/// let hits = compares("if phase != Some(&P::Failed) { }");
/// assert_eq!(hits.len(), 1);
/// assert_eq!(hits[0].1, "phase");
/// assert_eq!(hits[0].2, "!=");
/// assert_eq!(hits[0].3, "Some(&P::Failed)");
/// ```
pub fn compares(text: &str) -> Vec<(usize, String, &'static str, String)> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < c.len() {
        let op = match (c[i], c[i + 1]) {
            // `a == b`, but not `<=`/`>=`/`!=`/`=>`/`===`.
            ('=', '=')
                if !matches!(c.get(i.wrapping_sub(1)), Some('<' | '>' | '!' | '='))
                    && c.get(i + 2) != Some(&'=') =>
            {
                "=="
            }
            ('!', '=') if c.get(i + 2) != Some(&'=') => "!=",
            _ => {
                i += 1;
                continue;
            }
        };
        let left = operand_left(&c, i);
        let right = operand_right(&c, i + 2);
        out.push((i, left, op, right));
        i += 2;
    }
    out
}

/// The expression immediately left of the operator at `at`, balanced.
fn operand_left(c: &[char], at: usize) -> String {
    let mut depth = 0i32;
    let mut j = at;
    // Skip the whitespace between the operand and the operator.
    while j > 0 && c[j - 1].is_whitespace() {
        j -= 1;
    }
    let end = j;
    while j > 0 {
        let ch = c[j - 1];
        match ch {
            ')' | ']' => depth += 1,
            '(' | '[' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            '{' | '}' | ';' => break,
            ',' if depth == 0 => break,
            '&' | '|' if depth == 0 && j >= 2 && c[j - 2] == ch => break,
            c0 if c0.is_whitespace() && depth == 0 => {
                // A rustfmt line break inside a method chain is not a boundary;
                // anything else is.
                let mut k = j;
                while k > 0 && c[k - 1].is_whitespace() {
                    k -= 1;
                }
                if c.get(j) == Some(&'.') || c.get(j) == Some(&'?') {
                    j = k;
                    continue;
                }
                break;
            }
            _ => {}
        }
        j -= 1;
    }
    normalize_ws(&c[j..end].iter().collect::<String>())
}

/// The expression immediately right of the operator ending at `at`, balanced.
fn operand_right(c: &[char], at: usize) -> String {
    let mut j = at;
    while c.get(j).is_some_and(|ch| ch.is_whitespace()) {
        j += 1;
    }
    let start = j;
    let mut depth = 0i32;
    while j < c.len() {
        if let Some(end) = char_lit_end(c, j) {
            j = end + 1;
            continue;
        }
        match c[j] {
            '(' | '[' => depth += 1,
            ')' | ']' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            '{' | '}' | ';' => break,
            ',' if depth == 0 => break,
            '&' | '|' if depth == 0 && c.get(j + 1) == Some(&c[j]) => break,
            ch if ch.is_whitespace() && depth == 0 => {
                let mut k = j;
                while c.get(k).is_some_and(|w| w.is_whitespace()) {
                    k += 1;
                }
                if matches!(c.get(k), Some('.') | Some('?')) {
                    j = k;
                    continue;
                }
                break;
            }
            _ => {}
        }
        j += 1;
    }
    normalize_ws(&c[start..j].iter().collect::<String>())
}

// --- Rule C: controller-side condition consts ------------------------------

/// Every `pub const <NAME>_CONDITION` declared in `text`, as
/// `(char index, name)`.
///
/// ```
/// use xtask::phases::condition_consts;
/// let hits = condition_consts("pub const PINNED_CONDITION: &str = ;\nconst X: u8 = 1;");
/// assert_eq!(hits[0].1, "PINNED_CONDITION");
/// assert_eq!(hits.len(), 1);
/// ```
pub fn condition_consts(text: &str) -> Vec<(usize, String)> {
    const HEAD: &str = "pub const ";
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find(HEAD) {
        let byte_at = from + rel;
        from = byte_at + HEAD.len();
        let name: String = text[from..]
            .chars()
            .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
            .collect();
        if name.ends_with("_CONDITION") {
            out.push((text[..byte_at].chars().count(), name));
        }
    }
    out
}
