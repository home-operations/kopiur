//! The anchored per-component identity glob: the one matcher admission and the
//! mover both use, and its admission-time validator.

#[cfg(doc)]
use super::IdentityMatcher;

/// Anchored per-component glob match: `*` matches any run of characters
/// (including none), `?` matches exactly one, everything else is literal. This
/// is the ONE matcher both admission (via
/// [`validate_component_glob`]) and the replication mover use, so what the
/// webhook admitted and what the mover selects cannot fork. Deliberately
/// dependency-free — no regex, no glob crate.
///
/// Matching is per identity **component** ([`IdentityMatcher`]): there is no
/// separator to cross, so `*` spanning the whole component is exactly the
/// intended "match anything here" semantics.
///
/// ```
/// use kopiur_api::snapshot_replication::component_glob_matches;
///
/// assert!(component_glob_matches("pg-*", "pg-main"));
/// assert!(component_glob_matches("*", ""));
/// assert!(component_glob_matches("data-?", "data-1"));
/// assert!(!component_glob_matches("pg", "pg-main"));   // anchored: whole component
/// assert!(!component_glob_matches("data-?", "data-12"));
/// assert!(component_glob_matches("*.internal", "billing.svc.internal"));
/// ```
pub fn component_glob_matches(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    let (mut pi, mut vi) = (0usize, 0usize);
    // Last `*` seen and the value position to retry from (classic backtracking
    // wildcard match, linear in practice).
    let mut star: Option<(usize, usize)> = None;
    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, vi));
            pi += 1;
        } else if let Some((sp, sv)) = star {
            // Let the last `*` swallow one more character and retry.
            pi = sp + 1;
            vi = sv + 1;
            star = Some((sp, sv + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Admission-time check that an [`IdentityMatcher`] component pattern is one
/// [`component_glob_matches`] can honor: non-empty, no control characters, and
/// none of the glob syntax this matcher deliberately does NOT support (`[...]`
/// character classes, `{...}` brace expansion). Rejecting those up front beats
/// silently matching them as literal characters — a `data[0-9]` that never
/// matches anything is the silent-no-op failure mode this repo designs out.
///
/// Returns the human-readable reason on failure (the caller wraps it in
/// [`ValidationError::InvalidFieldValue`](crate::ValidationError::InvalidFieldValue)
/// with the field path).
///
/// ```
/// use kopiur_api::snapshot_replication::validate_component_glob;
///
/// assert!(validate_component_glob("pg-*").is_ok());
/// assert!(validate_component_glob("*").is_ok());
/// assert!(validate_component_glob("").is_err());
/// assert!(validate_component_glob("data[0-9]").is_err());
/// assert!(validate_component_glob("a{b,c}").is_err());
/// ```
pub fn validate_component_glob(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err(
            "must not be empty — omit the component to match anything, or use \"*\"".to_string(),
        );
    }
    for c in pattern.chars() {
        match c {
            '[' | ']' | '{' | '}' => {
                return Err(format!(
                    "contains {c:?}; only the \"*\" and \"?\" wildcards are supported"
                ));
            }
            c if c.is_control() => {
                return Err("must not contain control characters".to_string());
            }
            _ => {}
        }
    }
    Ok(())
}
