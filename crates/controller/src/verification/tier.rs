//! Verification tiers and the **pure** due/wakeup scheduling decisions: which
//! tier is due ([`due_tier`]) and when the policy must next be reconciled
//! ([`next_verify_wakeup`]).

use crate::snapshot_schedule::{
    SLOT_REQUEUE_CAP as REQUEUE_CAP, SLOT_REQUEUE_RUNNING as REQUEUE_RUNNING, cron_spec_slot,
    sleep_until_slot,
};
use chrono::{DateTime, Utc};
use kopiur_api::Verification;
use kopiur_api::common::ScheduleDefaults;
use std::time::Duration;

/// Requeue while verification is gated (no verifiable snapshot yet, #168). The
/// steady policy cadence — deliberately NOT [`REQUEUE_RUNNING`]'s 30s hot loop,
/// which [`next_verify_wakeup`] would otherwise produce for the past-due catch-up
/// slot. The first successful backup re-reconciles the policy promptly via its
/// child-Snapshot watch, so this never delays the first real verify.
pub(super) const REQUEUE_GATED: Duration = Duration::from_secs(300);

/// Which verification tier to run, mirroring `MaintenanceMode`. Deep subsumes quick
/// (a deep restore-test is the stronger proof), so when both are due, deep wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyTierKind {
    /// Blob-level `kopia snapshot verify`.
    Quick,
    /// Scratch-restore restorability test.
    Deep,
}

impl VerifyTierKind {
    /// Stable one-char tag for the per-slot Job name.
    pub(super) fn tag(self) -> &'static str {
        match self {
            VerifyTierKind::Quick => "q",
            VerifyTierKind::Deep => "d",
        }
    }
}

/// The instant after which to search for `tier`'s next slot: its last run (from
/// `status.lastVerified` for the freshest known verify) or a year ago so the first
/// reconcile fires. Both tiers share `lastVerified` (a single surfaced timestamp),
/// which is conservative: a just-run quick verify briefly defers a due deep one,
/// re-evaluated on the next reconcile.
fn tier_after(last_verified: Option<DateTime<Utc>>, now: DateTime<Utc>) -> DateTime<Utc> {
    last_verified.unwrap_or_else(|| now - chrono::Duration::days(365))
}

/// Decide which verification tier is due now, preferring deep (it subsumes quick).
/// Returns the tier + its scheduled slot, or `None` if nothing is due. Pure given
/// the policy's `verification`, the seed, the last-verified time, `now`, the
/// repository's `scheduleDefaults` (`repo_defaults`, GitHub #174 item 3), and
/// whether verification is `unlocked` ([`verification_unlocked`](super::verification_unlocked)) — a locked policy
/// is never due (the #168 gate), so the catch-up slot is not consumed until a
/// snapshot exists.
pub fn due_tier(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
    unlocked: bool,
) -> Option<(VerifyTierKind, DateTime<Utc>)> {
    if !unlocked {
        return None;
    }
    let after = tier_after(last_verified, now);
    if let Some(d) = &verification.deep
        && let Ok(slot) = cron_spec_slot(seed, &d.schedule, None, after, repo_defaults)
        && now >= slot
    {
        return Some((VerifyTierKind::Deep, slot));
    }
    // `quick.schedule == None` ⇒ quick tier disabled. This is the old-shape
    // decode-tolerance path: a stale persisted `quick: {cron: ...}` decodes as
    // `schedule: None`, so the quick tier is simply not due (never panics/wedges);
    // new writes with the old shape are rejected at admission.
    if let Some(q) = &verification.quick
        && let Some(schedule) = &q.schedule
        && let Ok(slot) = cron_spec_slot(seed, schedule, None, after, repo_defaults)
        && now >= slot
    {
        return Some((VerifyTierKind::Quick, slot));
    }
    None
}

/// How long until the next verification slot (either tier), measured from
/// `last_verified`. Floored at the running cadence, capped by `REQUEUE_CAP`.
pub fn next_verify_wakeup(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Duration {
    let after = tier_after(last_verified, now);
    let mut earliest: Option<DateTime<Utc>> = None;
    for spec in [
        verification
            .quick
            .as_ref()
            .and_then(|q| q.schedule.as_ref()),
        verification.deep.as_ref().map(|d| &d.schedule),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(slot) = cron_spec_slot(seed, spec, None, after, repo_defaults) {
            earliest = Some(earliest.map_or(slot, |e| e.min(slot)));
        }
    }
    match earliest {
        // A future slot: sleep until it (floored/capped). A past-due slot: the
        // prompt 30s cadence, since the caller then spawns and tracks the Job.
        Some(_) => sleep_until_slot(earliest, now, REQUEUE_RUNNING, REQUEUE_CAP),
        // No live schedule at all (e.g. an old-shape quick-only policy whose
        // `quick.schedule` decoded to `None`, with no deep): nothing will ever come
        // due, so floor at the steady cadence rather than the 30s hot loop.
        None => REQUEUE_GATED,
    }
}

/// The requeue delay when no verify tier is due, honoring the #168 gate. A gated
/// policy (`!unlocked`) requeues at the steady cadence ([`REQUEUE_GATED`]) — never
/// [`next_verify_wakeup`]'s past-due 30s hot loop — since it is re-triggered by its
/// first successful child Snapshot. An unlocked policy sleeps until its next slot
/// (capped by [`REQUEUE_CAP`]). Pure so the gated-vs-scheduled requeue is testable.
pub(super) fn idle_requeue(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
    unlocked: bool,
) -> Duration {
    if unlocked {
        next_verify_wakeup(verification, seed, last_verified, now, repo_defaults).min(REQUEUE_CAP)
    } else {
        REQUEUE_GATED
    }
}
