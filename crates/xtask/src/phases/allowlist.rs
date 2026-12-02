//! The reviewed-exemption file (`crates/xtask/phase-allowlist.yaml`) and the
//! whitespace/code normalization its snippets are matched under.

use anyhow::Result;
use serde::Deserialize;

use super::ALLOWLIST_REL;

// --- the allowlist file ----------------------------------------------------

/// One reviewed exemption.
#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    /// Workspace-relative path, `/`-separated — exactly as [`Finding::file`](super::Finding::file)
    /// prints it. No globs: an exemption names the file it was reviewed in.
    pub file: String,
    /// The construct this exempts, matched **whitespace-normalized** so a
    /// rustfmt reflow does not invalidate it.
    pub snippet: String,
    /// Why this is exempt. Required — an exemption without a reason is how the
    /// list rots into a rubber stamp.
    pub reason: String,
}

impl Entry {
    /// The `(file, canonical snippet)` pair this entry covers.
    pub fn key(&self) -> (String, String) {
        (self.file.clone(), normalize_code(&self.snippet))
    }
}

/// The parsed `phase-allowlist.yaml`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Allowlist {
    /// Constructs knowingly left as they are.
    #[serde(default)]
    pub allow: Vec<Entry>,
}

impl Allowlist {
    /// Read and parse the checked-in allowlist.
    pub fn load() -> Result<Self> {
        crate::yaml::load_checked_in(ALLOWLIST_REL)
    }
}

/// Collapse every run of whitespace to a single space and trim.
///
/// This is what makes a snippet key survive rustfmt: `a\n    == b` and `a == b`
/// are the same key.
///
/// ```
/// use xtask::phases::normalize_ws;
/// assert_eq!(normalize_ws("  a\n   ==\tb "), "a == b");
/// ```
pub fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The canonical form a snippet is *matched* by: [`normalize_ws`], then drop
/// every remaining space that is not between two identifier characters.
///
/// [`normalize_ws`] alone is not reflow-proof, because rustfmt breaking a method
/// chain leaves a space no one-line form has (`repo.status .as_ref()`). In Rust
/// a space only carries meaning between two word tokens (`as u8`, `_ if x`), so
/// dropping the rest is lossless for this purpose and makes the key identical
/// whichever way the formatter laid the expression out. Snippets are stored and
/// printed in the readable [`normalize_ws`] form; only the *key* is canonical.
///
/// ```
/// use xtask::phases::normalize_code;
/// assert_eq!(normalize_code("repo.status\n    .as_ref()"), "repo.status.as_ref()");
/// assert_eq!(normalize_code("repo.status.as_ref()"), "repo.status.as_ref()");
/// assert_eq!(normalize_code("phase != Some(&P::Failed)"), "phase!=Some(&P::Failed)");
/// assert_eq!(normalize_code("_ if n > 3 =>"), "_ if n>3=>");
/// ```
pub fn normalize_code(s: &str) -> String {
    let c: Vec<char> = normalize_ws(s).chars().collect();
    let word = |ch: Option<&char>| ch.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    let mut out = String::with_capacity(c.len());
    for (i, ch) in c.iter().enumerate() {
        if *ch == ' ' && !(word(c.get(i.wrapping_sub(1))) && word(c.get(i + 1))) {
            continue;
        }
        out.push(*ch);
    }
    out
}
