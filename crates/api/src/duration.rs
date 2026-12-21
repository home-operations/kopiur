//! Go-style duration strings used across the CRDs (`30m`, `1h`, `90s`, `2h30m`).
//!
//! Lives in `kopiur-api` (not the controller) so the admission validators and
//! the reconcilers parse the exact same grammar — a value the webhook admits
//! must never fail to parse at reconcile time.

use std::time::Duration;

/// Parse a Go-style duration string used in the CRDs: a single unit (`30m`,
/// `1h`, `90s`), a compound of whole-number `h`/`m`/`s` segments (`2h30m`,
/// `1h30m15s`, in any order, as Go's `time.ParseDuration` allows), or a bare
/// number of seconds. Returns `None` for unparseable input.
///
/// Deliberately narrower than Go in two ways: no decimals (`1.5h`) and no
/// sub-second units (`ms`, `us`, `ns`). Every CRD field using this grammar is
/// coarse (seconds and up), and [`render_go_duration`] only ever emits whole
/// units, so admitting a fraction would accept a value the operator cannot
/// represent back.
pub fn parse_go_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    parse_single_unit(s).or_else(|| parse_compound(s))
}

/// The single-unit (or bare-seconds) grammar this function has always accepted,
/// kept byte-for-byte so no value admitted before compound support changes
/// meaning (it tolerates a space before the unit and a leading `+`).
fn parse_single_unit(s: &str) -> Option<Duration> {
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

/// A compound duration: one or more `<digits><h|m|s>` segments with nothing
/// between them (`2h30m`, `30m2h`, `1h30m15s`). Strict where
/// [`parse_single_unit`] is lenient — ASCII digits only, no sign, no
/// whitespace — because there is no legacy value to stay compatible with.
/// Every multiply and every add is checked, so an absurd value is `None`
/// rather than a wrapped duration.
fn parse_compound(s: &str) -> Option<Duration> {
    let mut total: u64 = 0;
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        if digits == 0 {
            return None;
        }
        let n: u64 = rest[..digits].parse().ok()?;
        let mut tail = rest[digits..].chars();
        let mult = match tail.next()? {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        // Go's `ms` lands here as `m` and leaves a numberless `s` segment,
        // which the `digits == 0` check above refuses on the next iteration.
        total = total.checked_add(n.checked_mul(mult)?)?;
        rest = tail.as_str();
    }
    Some(Duration::from_secs(total))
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
