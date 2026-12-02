//! Go-style duration strings used across the CRDs (`30m`, `1h`, `90s`).
//!
//! Lives in `kopiur-api` (not the controller) so the admission validators and
//! the reconcilers parse the exact same grammar — a value the webhook admits
//! must never fail to parse at reconcile time.

use std::time::Duration;

/// Parse a Go-style duration string used in the CRDs (`30m`, `1h`, `90s`, or a
/// bare number of seconds). Returns `None` for unparseable input.
pub fn parse_go_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Support a single unit suffix (s/m/h) or a bare number of seconds.
    let (num, mult) = if let Some(stripped) = s.strip_suffix('h') {
        (stripped, 3600u64)
    } else if let Some(stripped) = s.strip_suffix('m') {
        (stripped, 60)
    } else if let Some(stripped) = s.strip_suffix('s') {
        (stripped, 1)
    } else {
        (s, 1)
    };
    // `checked_mul` so an absurd value (`9999999999999999h`) returns `None` — the
    // webhook then rejects it instead of panicking (debug) or wrapping to a garbage
    // duration (release) on the unchecked multiply.
    num.trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .map(Duration::from_secs)
}

/// Render a [`Duration`] back to a Go-style duration string, using the largest unit that
/// divides it exactly (`21600s` → `"6h"`, `1200s` → `"20m"`, else `"{n}s"`).
///
/// Round-trips through [`parse_go_duration`] by construction — it emits only the
/// single-unit grammar that function accepts. Two callers need it:
///
/// - **kopia argv.** Durations that reach a kopia CLI flag must never be the user's raw
///   text. kopia's `time.ParseDuration` REJECTS a bare number (`--epoch-min-duration=3600`
///   → `time: missing unit in duration "3600"`) while `parse_go_duration` happily accepts
///   one — so passing the string through would admit at the webhook and crash in the mover,
///   breaking this module's stated contract. Parse, then render, and the mismatch is gone.
/// - **Status mirrors.** kopia reports durations as `time.Duration` nanoseconds; rendering
///   them through here is what makes `status` comparable to `spec` and stable across
///   reconciles (no `"24h"` vs `"24h0m0s"` ambiguity).
pub fn render_go_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs != 0 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs != 0 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Resolve an optional policy timeout string to an effective deadline duration,
/// with the semantics every `*.timeout` field shares (`spec.preflight.timeout`,
/// `spec.staging.timeout`): absent ⇒ `default`; parsed-zero (`0`/`0s`) ⇒ `None`
/// (indefinite — never expires); unparseable ⇒ `default` (defensive only — the
/// webhook rejects unparseable values at admission).
pub fn resolve_timeout(spec: Option<&str>, default: Duration) -> Option<Duration> {
    match spec {
        None => Some(default),
        Some(s) => match parse_go_duration(s) {
            Some(d) if d.is_zero() => None,
            Some(d) => Some(d),
            None => Some(default),
        },
    }
}

#[cfg(test)]
mod tests;
