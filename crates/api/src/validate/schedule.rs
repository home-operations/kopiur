//! Schedule surfaces: cron shape, jitter (parse + bounds), timezone, and the
//! non-blocking cadence / Job-name-length admission warnings.

use crate::error::{ScheduleError, ValidationError, ValidationResult};

/// A cron expression parses with the same parser the controller uses at runtime, so
/// bad expressions are rejected at apply time, not at first reconcile (ADR §4.1).
///
/// `croner` 2.x does not implement Jenkins-style `H`. Since kopiur resolves `H`
/// deterministically in [`crate::jitter::substitute_h`] (not in the parser), we
/// substitute every `H` field with the fixed placeholder `0` purely to validate the
/// expression's *shape* here. The real `H` spread is produced at scheduling time.
///
/// ```
/// use kopiur_api::validate::validate_cron;
/// use kopiur_api::{ScheduleError, ValidationError};
///
/// // Valid 5-field crons pass — including Jenkins-style `H` (resolved later).
/// assert!(validate_cron("0 2 * * *").is_ok());
/// assert!(validate_cron("H 2 * * *").is_ok());
///
/// // Garbage is rejected at apply time, not at first reconcile (ADR §4.1).
/// assert!(matches!(
///     validate_cron("not a cron"),
///     Err(ValidationError::Schedule(ScheduleError::InvalidCron { .. })),
/// ));
/// ```
pub fn validate_cron(expr: &str) -> ValidationResult {
    let probe = expr
        .split_whitespace()
        .map(|f| if f == "H" { "0" } else { f })
        .collect::<Vec<_>>()
        .join(" ");
    match crate::jitter::cron_parser().parse(&probe) {
        Ok(_) => Ok(()),
        Err(e) => Err(ScheduleError::InvalidCron {
            expr: expr.to_string(),
            reason: e.to_string(),
        }
        .into()),
    }
}

/// A non-blocking admission WARNING (never a rejection) when a schedule's cron
/// fires more often than hourly (issue #249). Every fire creates one per-run
/// `Snapshot` CR per source, and they accumulate up to the `SnapshotPolicy`
/// retention window — each terminal one is then re-reconciled for that whole
/// window — so a sub-hourly cadence with a wide (or absent) retention can produce
/// thousands of CRs. Sub-hourly is legitimate for some workloads, so this is a
/// footgun heads-up, not a block.
///
/// Pure and cron-only: the schedule webhook is client-less and can't read the
/// referenced policy's retention, so the message states the cadence and the
/// CR-count relationship rather than an exact number. `None` for an hourly-or-slower
/// cadence, or a cron that doesn't parse (that error is surfaced by [`validate_cron`]).
pub fn schedule_cr_growth_warning(cron: &str) -> Option<String> {
    let fires = schedule_fires_per_hour(cron)?;
    if fires <= 1 {
        return None;
    }
    Some(format!(
        "schedule fires ~{fires}×/hour and each fire creates a Snapshot CR per source, kept \
         for the SnapshotPolicy retention window — this can add up to thousands of CRs. If \
         unintended, use a coarser schedule or bound SnapshotPolicy.spec.retention. See \
         https://kopiur.home-operations.com/backups/#how-many-snapshot-crs-will-i-have"
    ))
}

/// A non-blocking admission WARNING (#547) when a CR's name is longer than
/// [`crate::consts::JOB_NAME_MAX`] (57) and its mover `Job` takes that exact name
/// (a `Snapshot`'s backup Job; a `Restore`'s Job is bounded by the controller
/// since #887, so admission no longer warns for it). Kubernetes 1.37's
/// `WorkloadWithJob` derives a `<job>-pgt-0` name that must fit 63 characters, so
/// such a Job breaks there. The Job cannot simply be renamed (its name is the
/// lookup key tying it to the CR), so admission says so up front. `None` when the
/// name fits.
pub fn job_name_length_warning(kind: &str, name: &str) -> Option<String> {
    use crate::consts::JOB_NAME_MAX;
    (name.len() > JOB_NAME_MAX).then(|| {
        format!(
            "{kind} name `{name}` is {} characters. Its mover Job uses the same name, and \
             Kubernetes 1.37+ (WorkloadWithJob) needs Job names of at most {JOB_NAME_MAX} \
             characters. Fix: use a {kind} name of {JOB_NAME_MAX} characters or fewer",
            name.len()
        )
    })
}

/// The scheduled-run sibling of [`job_name_length_warning`] (#547): every fire of
/// a `SnapshotSchedule` creates a `Snapshot` named `<schedule>-<YYYYMMDDHHMMSS>`
/// (15 more characters), whose backup Job takes that name. `None` when those
/// names fit [`crate::consts::JOB_NAME_MAX`].
pub fn scheduled_job_name_length_warning(schedule_name: &str) -> Option<String> {
    use crate::consts::JOB_NAME_MAX;
    // `-` + the 14-digit `%Y%m%d%H%M%S` slot stamp.
    const SLOT_SUFFIX: usize = 15;
    let max = JOB_NAME_MAX - SLOT_SUFFIX;
    (schedule_name.len() > max).then(|| {
        format!(
            "SnapshotSchedule name `{schedule_name}` is {} characters, so each run's Snapshot \
             and backup Job get a {}-character name. Kubernetes 1.37+ (WorkloadWithJob) needs \
             Job names of at most {JOB_NAME_MAX} characters. Fix: use a schedule name of {max} \
             characters or fewer",
            schedule_name.len(),
            schedule_name.len() + SLOT_SUFFIX
        )
    })
}

/// Count how many times `cron` fires within one representative active hour. Pure and
/// clock-free — anchored on the cron's FIRST fire from a fixed instant (not a fixed
/// calendar hour), so a day-of-week / day-of-month constrained cron is measured
/// during an hour it is actually active. `H` tokens are substituted to a fixed value
/// first (they pick a minute within the window, not the cadence, so the count is
/// H-independent). `None` if the cron doesn't parse.
fn schedule_fires_per_hour(cron: &str) -> Option<u32> {
    use chrono::{Duration, TimeZone, Utc};
    let probe = cron
        .split_whitespace()
        .map(|f| if f == "H" { "0" } else { f })
        .collect::<Vec<_>>()
        .join(" ");
    let parsed = crate::jitter::cron_parser().parse(&probe).ok()?;
    let anchor = Utc.with_ymd_and_hms(2001, 1, 1, 0, 0, 0).single()?;
    let first = parsed.find_next_occurrence(&anchor, true).ok()?;
    let horizon = first + Duration::hours(1);
    let mut cursor = first;
    let mut count = 0u32;
    // The cron grammar has no seconds field, so at most 60 fires/hour; cap defensively.
    for _ in 0..61 {
        let next = parsed.find_next_occurrence(&cursor, true).ok()?;
        if next >= horizon {
            break;
        }
        count += 1;
        cursor = next + Duration::seconds(1);
    }
    Some(count)
}

/// Validate an optional Go-style `jitter` duration (`30m`, `1h`, …) against the SAME
/// parser the controller uses at scheduling time, so a typo or an out-of-range value
/// is rejected at apply time rather than silently degrading to *no jitter* at the
/// next reconcile (`parse_go_duration` returns `None`, which the schedule treats as a
/// zero offset). `None` (no jitter) is always valid. `field` names the path for the
/// error message (e.g. `spec.schedule.jitter`).
pub fn validate_jitter(field: &str, jitter: Option<&str>) -> ValidationResult {
    if let Some(j) = jitter
        && crate::duration::parse_go_duration(j).is_none()
    {
        return Err(ValidationError::InvalidFieldValue {
            field: field.to_string(),
            reason: format!(
                "{j:?} is not a valid duration. Fix: use a Go-style duration like 30s, 5m, or 1h"
            ),
        });
    }
    Ok(())
}

/// The largest jitter window any cron may carry: 24 hours.
///
/// Jitter is a deterministic spread WITHIN a cron period, not an offset that moves
/// the schedule. Beyond a day the spread exceeds every cadence kopiur schedules
/// (the coarsest built-in default is a daily full maintenance), so a larger value
/// is always a misunderstanding — typically an attempt to say "run 30h after the
/// slot", which jitter cannot express.
pub const MAX_JITTER: std::time::Duration = std::time::Duration::from_secs(86_400);

/// Validate a **present** Go-style `jitter` duration: it must parse (same parser
/// [`validate_jitter`] and the scheduler use) AND must not exceed [`MAX_JITTER`].
///
/// The bounds half is a TIGHTENING of an existing rule, so it is admission-only —
/// the controller re-runs the shared aggregates as a hard stop at reconcile, and
/// adding this to one of them would brick a stored CR carrying an over-24h jitter
/// rather than merely refusing the next edit. Call it from the webhook's per-kind
/// `validate_*_admission_extras`, never from a shared aggregate.
///
/// Takes a bare `&str` (not `Option<&str>`) because every caller is already inside
/// an `if let Some(j)` over the field it is checking.
///
/// ```
/// use kopiur_api::validate::validate_jitter_bounds;
///
/// assert!(validate_jitter_bounds("spec.schedule.jitter", "10m").is_ok());
/// // Exactly the cap is fine; a second past it is not.
/// assert!(validate_jitter_bounds("spec.schedule.jitter", "24h").is_ok());
/// assert!(validate_jitter_bounds("spec.schedule.jitter", "86401s").is_err());
/// // Garbage is rejected by the parse half.
/// assert!(validate_jitter_bounds("spec.schedule.jitter", "soon").is_err());
/// ```
pub fn validate_jitter_bounds(field: &str, jitter: &str) -> ValidationResult {
    // Parse first, reusing `validate_jitter` so a typo reads identically whichever
    // validator catches it. Its `None` arm is the only unparseable case, so a bare
    // `let else` back into that same error keeps this panic-free rather than
    // leaning on an `expect` that "cannot" fire.
    let Some(parsed) = crate::duration::parse_go_duration(jitter) else {
        validate_jitter(field, Some(jitter))?;
        // Unreachable in practice (validate_jitter rejects exactly what fails to
        // parse) — but expressed as a value, not a panic: this is backup software.
        return Ok(());
    };
    if parsed > MAX_JITTER {
        return Err(ValidationError::InvalidFieldValue {
            field: field.to_string(),
            reason: format!(
                "jitter of {jitter} exceeds the 24h maximum. Fix: use a window smaller than \
                 the cron period (e.g. 10m); put a fixed offset in the cron expression instead"
            ),
        });
    }
    Ok(())
}

/// Validate an optional IANA timezone name against the same `chrono-tz` database the
/// controller uses at scheduling time, so a typo (e.g. `America/Chicgo`) is rejected at
/// apply time rather than silently resolving to UTC at the next reconcile. `None` (use
/// the controller default) is always valid.
///
/// ```
/// use kopiur_api::validate::validate_timezone;
///
/// assert!(validate_timezone(None).is_ok());
/// assert!(validate_timezone(Some("America/Chicago")).is_ok());
/// assert!(validate_timezone(Some("UTC")).is_ok());
/// assert!(validate_timezone(Some("America/Chicgo")).is_err());
/// ```
pub fn validate_timezone(name: Option<&str>) -> ValidationResult {
    match name {
        None => Ok(()),
        Some(tz) if tz.parse::<chrono_tz::Tz>().is_ok() => Ok(()),
        Some(tz) => Err(ScheduleError::InvalidTimezone {
            name: tz.to_string(),
        }
        .into()),
    }
}
