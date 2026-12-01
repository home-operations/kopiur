//! Deterministic schedule jitter and Jenkins-style `H` substitution (ADR §4.1).
//!
//! Jitter MUST be **deterministic**: HA operator replicas compute identical fire
//! times without coordinating, and a controller restart re-derives the same value
//! without persisting it (ADR §4.1, SKILL "Scheduling"). That rules out any RNG
//! and any reliance on the wall clock. The offset is a pure function of
//! `(seed, slot_start)`.
//!
//! ### Why a hand-rolled hash
//!
//! `std::collections::hash_map::DefaultHasher` is explicitly **not** guaranteed
//! stable across Rust releases, so a value persisted/expected by one build could
//! differ after a toolchain bump — fatal for "identical across replicas/restarts".
//! We therefore inline **FNV-1a (64-bit)**, whose constants are fixed by the
//! algorithm and will never change. No external dependency is added.
//!
//! ### Cron `H`
//!
//! `croner` does not implement Jenkins-style `H`. Kopiur treats `H` as
//! "deterministic hashed jitter within the field's range," resolved *here* (not in
//! the cron parser). [`substitute_h`] rewrites each `H` in a 5-field cron to a
//! concrete value derived from the same FNV hash of the seed, so the resolved
//! expression is stable per `SnapshotSchedule` and parseable by `croner`.
//! [`crate::validate::validate_cron`] validates the *shape* by substituting a fixed
//! placeholder; this function produces the *spread*.

use std::time::Duration;

/// FNV-1a 64-bit offset basis.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Stable 64-bit FNV-1a hash of `(seed, slot_start)`. Fixed forever by the
/// algorithm — safe to rely on across builds and replicas.
fn fnv1a(seed: &str, slot_start_unix: i64) -> u64 {
    let mut h = FNV_OFFSET;
    for b in seed.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    // Mix the slot as 8 little-endian bytes so adjacent slots diverge widely.
    for b in slot_start_unix.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Deterministic jitter offset in `[0, max)`, derived from a stable hash of
/// `(seed, slot_start_unix)`. NO RNG, NO clock.
///
/// `seed` should be a stable per-schedule key — the ADR specifies
/// `SnapshotSchedule.UID` (combined here with the slot's wall-clock start). The same
/// `(seed, slot_start, max)` always yields the same `Duration`; different seeds or
/// slots spread across the window. `max == 0` yields `Duration::ZERO`.
///
/// Resolution is whole seconds: jitter windows are minutes-to-hours, sub-second
/// precision is meaningless for cron slots, and integer seconds keep the value
/// trivially reproducible across languages if the mover ever re-derives it.
///
/// ```
/// use std::time::Duration;
/// // Re-exported from the crate root as `jitter_offset`.
/// use kopiur_api::jitter_offset;
///
/// let max = Duration::from_secs(1800); // 30m window
/// // Deterministic: the same (seed, slot, max) always yields the same offset —
/// // HA replicas and restarts agree without coordination (ADR §4.1).
/// let a = jitter_offset("schedule-uid", 1_700_000_000, max);
/// let b = jitter_offset("schedule-uid", 1_700_000_000, max);
/// assert_eq!(a, b);
/// assert!(a < max);
/// // A zero window means no jitter.
/// assert_eq!(jitter_offset("uid", 123, Duration::ZERO), Duration::ZERO);
/// ```
pub fn offset(seed: &str, slot_start_unix: i64, max: Duration) -> Duration {
    let max_secs = max.as_secs();
    if max_secs == 0 {
        return Duration::ZERO;
    }
    let h = fnv1a(seed, slot_start_unix);
    // Modulo a u64 hash by the window width in seconds → uniform-enough offset.
    let offset_secs = h % max_secs;
    Duration::from_secs(offset_secs)
}

/// Resolve Jenkins-style `H` tokens in a 5-field cron expression to concrete,
/// deterministic values derived from `seed`. Each field's `H` maps into that
/// field's natural range (minute 0–59, hour 0–23, day-of-month 1–28, month 1–12,
/// day-of-week 0–6) using a distinct mix of the seed hash, so two `H`s in the same
/// expression don't collapse to the same number.
///
/// Returns the rewritten expression. Non-`H` fields pass through unchanged. If the
/// expression isn't 5 whitespace-separated fields it is returned unchanged (shape
/// validation is [`crate::validate::validate_cron`]'s job).
///
/// ```
/// use kopiur_api::substitute_h;
///
/// // Each `H` resolves to a concrete, deterministic value in the field's range;
/// // non-`H` fields are untouched.
/// let out = substitute_h("H 2 * * *", "schedule-uid");
/// let fields: Vec<&str> = out.split_whitespace().collect();
/// let minute: u64 = fields[0].parse().expect("H -> a minute");
/// assert!(minute < 60);
/// assert_eq!(&fields[1..], &["2", "*", "*", "*"]);
///
/// // Deterministic per seed; different schedules land in different minutes.
/// assert_eq!(substitute_h("H 2 * * *", "uid"), substitute_h("H 2 * * *", "uid"));
/// assert_ne!(substitute_h("H 2 * * *", "uid-a"), substitute_h("H 2 * * *", "uid-b"));
/// ```
pub fn substitute_h(expr: &str, seed: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return expr.to_string();
    }
    // (min_inclusive, range_width) per standard cron field.
    const RANGES: [(u64, u64); 5] = [
        (0, 60), // minute 0-59
        (0, 24), // hour 0-23
        (1, 28), // day-of-month 1-28 (28 keeps it valid in every month)
        (1, 12), // month 1-12
        (0, 7),  // day-of-week 0-6
    ];
    let base = fnv1a(seed, 0);
    let resolved: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if *f == "H" {
                let (lo, width) = RANGES[i];
                // Distinct rotation per field index so multiple H's diverge.
                let mixed = base.rotate_left((i as u32 + 1) * 7);
                (lo + (mixed % width)).to_string()
            } else {
                (*f).to_string()
            }
        })
        .collect();
    resolved.join(" ")
}

/// The ONE cron grammar Kopiur accepts: standard 5-field expressions. croner 3
/// defaults to *optional* seconds and year fields (6/7-field Quartz-style
/// patterns would parse), which would silently widen the admission-validated
/// CRD surface and break [`substitute_h`]'s positional field math — every
/// parse in the workspace (webhook validator AND controller scheduler) must go
/// through this parser so the grammar cannot drift between them.
pub fn cron_parser() -> croner::parser::CronParser {
    croner::parser::CronParser::builder()
        .seconds(croner::parser::Seconds::Disallowed)
        .year(croner::parser::Year::Disallowed)
        .build()
}

#[cfg(test)]
mod tests;
