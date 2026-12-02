//! The pinned slot's cron TIMING inputs — timezone, jitter window and cron —
//! and when a pin is stale: what a pin recorded ([`PinnedSlot`]), what this
//! reconcile resolved ([`ScheduleResolution`]), and the pure decisions that
//! combine them without ever letting a degraded pass move an established pin.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

#[cfg(test)]
use kopiur_api::common::ScheduleDefaults;
use kopiur_api::common::{TimezoneAmbiguity, resolve_tz};

#[cfg(doc)]
use super::next_fire;
use super::parse_go_duration;

/// What a pinned `nextSchedule` recorded about *how* its wall-clock slot was
/// computed — the inputs to [`next_fire`] that can change underneath a pin: the
/// timezone and jitter window (either may be INHERITED from the target repository's
/// `scheduleDefaults`) and the schedule's own cron expression. Each is `None` on
/// legacy pins written before the respective field existed.
///
/// A struct rather than adjacent `Option<&str>` parameters: they are the same
/// type and would silently swap at a call site.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinnedSlot<'a> {
    /// `status.nextSchedule.timezone` — the IANA zone the cron was evaluated in.
    pub timezone: Option<&'a str>,
    /// `status.nextSchedule.jitter` — the Go-style jitter window the slot was
    /// spread by (`None` also means "this slot carried no jitter").
    pub jitter: Option<&'a str>,
    /// `status.nextSchedule.cron` — the `spec.schedule.cron` the slot was computed
    /// from. Never inherited: it is the schedule's own spec value.
    pub cron: Option<&'a str>,
}

/// **Pure.** Whether a pinned `nextSchedule` slot must be recomputed because the
/// effective cron *timing inputs* changed since it was pinned: the timezone
/// (`pinned.timezone` vs `effective_tz`) or the deterministic jitter window
/// (`pinned.jitter` vs `effective_jitter`). Either may change without any edit to
/// this `SnapshotSchedule` — both are inherited from the target repository's
/// `scheduleDefaults` when the schedule doesn't set its own — so without this the
/// edit would only take effect an arbitrary slot later.
///
/// Determinism guard, applied to BOTH inputs independently: returns `false` for an
/// equal value AND for an absent recorded value, so the steady state never
/// recomputes — no jitter churn on every reconcile, and no one-time churn for
/// schedules upgraded across the addition of either field. A recompute is triggered
/// only by an observed, recorded value that actually differs.
///
/// The jitter comparison is on the PARSED window, not the raw string, so a
/// re-spelling (`60m` → `1h`) is correctly seen as unchanged: a needless recompute
/// is not free — it re-anchors `next_fire` at `now`, which can skip a slot whose
/// jitter offset has not yet elapsed.
///
/// The cron arm (#545) compares `pinned.cron` against `effective_cron` (the live
/// `spec.schedule.cron`) with whitespace normalized, for the same reason: re-spacing
/// `0  3 * * *` is not an edit. It shares the absent-means-unchanged rule, and for
/// this field that rule is load-bearing, not just churn avoidance. Helm never
/// upgrades a chart's `crds/` directory, so an apiserver can keep serving a
/// `SnapshotSchedule` schema that predates `nextSchedule.cron` — and a structural
/// schema PRUNES unknown fields. On such a cluster every pin this controller writes
/// comes back without `cron`. If "absent" meant "recompute", every reconcile would
/// re-pin the slot forward from `now`, and the schedule would never fire again.
pub fn pin_needs_recompute(
    effective_cron: &str,
    pinned: PinnedSlot<'_>,
    effective_tz: Tz,
    effective_jitter: Option<&str>,
) -> bool {
    let tz_changed = pinned.timezone.is_some_and(|p| p != effective_tz.name());
    let jitter_changed = pinned
        .jitter
        .is_some_and(|p| jitter_window(Some(p)) != jitter_window(effective_jitter));
    let cron_changed = pinned
        .cron
        .is_some_and(|p| normalize_cron(p) != normalize_cron(effective_cron));
    tz_changed || jitter_changed || cron_changed
}

/// A cron expression with runs of whitespace collapsed to single spaces, so the
/// pin comparison sees `0  3 * * *` and `0 3 * * *` as the same schedule.
fn normalize_cron(cron: &str) -> String {
    cron.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Test helper: a repository `scheduleDefaults` carrying ONLY a timezone — the
/// pre-jitter shape, and therefore the byte-identical-regression baseline every
/// consumer's inheritance test is written against. Lives beside the scheduling
/// kernel (`next_fire`, `parse_go_duration`) that all five cron consumers import,
/// so there is one definition rather than five.
#[cfg(test)]
pub(crate) fn tz_defaults(timezone: &str) -> ScheduleDefaults {
    ScheduleDefaults {
        timezone: Some(timezone.to_string()),
        jitter: None,
    }
}

/// Test helper: a repository `scheduleDefaults` carrying ONLY a jitter window.
#[cfg(test)]
pub(crate) fn jitter_defaults(jitter: &str) -> ScheduleDefaults {
    ScheduleDefaults {
        timezone: None,
        jitter: Some(jitter.to_string()),
    }
}

/// Parse a raw jitter string into the window [`next_fire`] consumes. One place, so
/// the pin comparison and the actual slot computation can never disagree about what
/// a given string means (an unparseable value is no jitter — the webhook rejects
/// those at admission, at both the schedule and the `scheduleDefaults` level).
pub(super) fn jitter_window(raw: Option<&str>) -> Option<StdDuration> {
    raw.and_then(parse_go_duration)
}

/// Outcome of resolving a `SnapshotSchedule`'s effective cron timing inputs
/// (timezone AND jitter window) for one reconcile. Distinguishes a genuine
/// resolution (referents read successfully) from a **degraded** pass (a referent
/// GET/list failed, or a matched policy/repo was missing) so the caller can honor
/// the invariant that *a transient referent failure must never invalidate an
/// established pin*: without this distinction the old `(Tz::UTC, None)`-on-failure
/// return was indistinguishable from a genuinely-resolved UTC, so an apiserver blip
/// would flap a `Europe/Berlin` pin to UTC timing and back. Jitter rides in the same
/// value rather than a parallel one precisely so it inherits that guarantee.
/// Internal to the reconciler — not serialized, so the status schema is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ScheduleResolution {
    /// Referents were read. `tz` is the effective zone and `ambiguity` is `Some` when
    /// matched policies' repositories disagreed on their timezone default (UTC in
    /// effect + a warn-only status condition); `jitter` is the effective window
    /// (`None` = no jitter, which is also where a jitter *disagreement* lands — it is
    /// warn-logged at resolution time rather than surfaced as a condition).
    Resolved {
        tz: Tz,
        ambiguity: Option<TimezoneAmbiguity>,
        jitter: Option<String>,
    },
    /// Resolution could not complete this reconcile (referent GET/list failure or a
    /// missing policy/repo). The controller keeps an established pin untouched and
    /// only self-heals a *first* pin.
    ///
    /// `own_tz` / `own_jitter` carry the schedule's OWN `spec.schedule.timezone` /
    /// `spec.schedule.jitter` when it set them. **An own value is not a lookup
    /// result**, so those halves are NOT degraded — only the genuinely inherited
    /// ones are unknown. Both are carried for the same reason and must stay
    /// symmetric: a schedule whose policy/repository is momentarily unreadable (a
    /// routine GitOps bundle-apply ordering, and a lookup this reconciler now makes
    /// for the jitter half even when the timezone is explicit) would otherwise
    /// first-pin UTC / UN-jittered instead of what the user wrote down, and an
    /// explicit EDIT to either would not invalidate its pin.
    ///
    /// The jitter half is the sharper of the two: because [`pin_needs_recompute`]'s
    /// jitter arm is `is_some_and` on the PINNED side (the upgrade-churn rule), a
    /// first pin that recorded no window is never revisited on recovery — so an
    /// un-jittered self-heal pin for a schedule that explicitly asked for jitter
    /// would be PERMANENT for that pin, which is exactly the stampede jitter exists
    /// to prevent.
    Degraded {
        own_tz: Option<Tz>,
        own_jitter: Option<String>,
    },
}

/// The cron timing inputs a slot is computed and pinned with for one reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EffectiveSchedule {
    pub(super) tz: Tz,
    pub(super) ambiguity: Option<TimezoneAmbiguity>,
    pub(super) jitter: Option<String>,
    /// The `spec.schedule.cron` the slot is computed from, recorded on the pin so
    /// a later edit to it is detected ([`pin_needs_recompute`]'s cron arm).
    pub(super) cron: String,
}

impl EffectiveSchedule {
    /// The parsed window to hand [`next_fire`].
    pub(super) fn window(&self) -> Option<StdDuration> {
        jitter_window(self.jitter.as_deref())
    }

    /// The `status.nextSchedule` object to pin. `jitter` is emitted as JSON `null`
    /// when no jitter applies, which — under the merge patch `io::patch_status`
    /// issues — DELETES a stale recorded window rather than leaving it to
    /// (incorrectly) invalidate every future pin. `cron` is always written, so
    /// every pin site (recompute, skip-expired, fire, first pin) records it.
    pub(super) fn pin_json(&self, at: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "at": at.to_rfc3339(),
            "timezone": self.tz.name(),
            "jitter": self.jitter,
            "cron": self.cron,
        })
    }
}

/// **Pure.** Decide the effective timing inputs, ambiguity signal, and whether the
/// pinned `nextSchedule` slot must be recomputed, given the pin's recorded values
/// (`pinned`) and this reconcile's [`ScheduleResolution`]. Exhaustive over the
/// resolution — no `_ =>`:
///
/// - `Resolved { .. }`: the pin is invalidated iff a recorded value actually differs
///   (via [`pin_needs_recompute`]); the resolved zone/window/ambiguity flow on to the
///   re-pin and status.
/// - `Degraded { own_tz, own_jitter }`: a transient referent failure must **never**
///   invalidate an established pin *on the halves it could not read*, so each
///   INHERITED half is held at the pin's own recorded value and is structurally
///   incapable of triggering a recompute (it is masked to absent on both sides of
///   the comparison). A half the schedule set ITSELF needed no lookup, so it stays
///   authoritative and an edit to it still invalidates the pin — unchanged from
///   before jitter inheritance made this function reachable while degraded. A legacy
///   pin with no recorded zone and no own zone resolves to UTC via [`resolve_tz`].
///   No ambiguity is asserted while degraded.
pub(super) fn resolve_pinned_slot(
    cron: &str,
    pinned: PinnedSlot<'_>,
    resolution: &ScheduleResolution,
) -> (EffectiveSchedule, bool) {
    match resolution {
        ScheduleResolution::Resolved {
            tz,
            ambiguity,
            jitter,
        } => (
            EffectiveSchedule {
                tz: *tz,
                ambiguity: ambiguity.clone(),
                jitter: jitter.clone(),
                cron: cron.to_string(),
            },
            pin_needs_recompute(cron, pinned, *tz, jitter.as_deref()),
        ),
        ScheduleResolution::Degraded { own_tz, own_jitter } => {
            // Per half: the schedule's own value if it set one (authoritative — no
            // lookup was needed), else the pin's own recorded value (held, because
            // this pass could not read what it would have inherited).
            let tz = own_tz.unwrap_or_else(|| resolve_tz(pinned.timezone));
            let jitter = own_jitter
                .clone()
                .or_else(|| pinned.jitter.map(str::to_string));
            // Mask each INHERITED half to absent on the pinned side: an absent
            // recorded value never recomputes, so an unreadable referent cannot move
            // the pin. An OWN half is compared for real. The cron is never
            // inherited — it is the schedule's own spec value, read without any
            // lookup — so it is never masked: a cron edit invalidates the pin even
            // on a degraded pass.
            let masked = PinnedSlot {
                timezone: own_tz.and(pinned.timezone),
                jitter: own_jitter.as_ref().and(pinned.jitter),
                cron: pinned.cron,
            };
            let needs_recompute = pin_needs_recompute(cron, masked, tz, jitter.as_deref());
            (
                EffectiveSchedule {
                    tz,
                    ambiguity: None,
                    jitter,
                    cron: cron.to_string(),
                },
                needs_recompute,
            )
        }
    }
}

/// **Pure.** The timing inputs to pin on the FIRST reconcile (no pin recorded yet).
/// Exhaustive over [`ScheduleResolution`] — no `_ =>`:
/// - `Resolved { .. }`: pin that zone and window (and surface any ambiguity).
/// - `Degraded { own_tz, own_jitter }`: pin each half the schedule set ITSELF (no
///   lookup was needed for those), and self-heal the inherited ones — UTC, no
///   jitter. Once referents recover, the pinned-slot branch recomputes into the
///   inherited zone/window (then stabilizes — see [`resolve_pinned_slot`]).
///
///   Pinning `own_jitter` here rather than `None` is load-bearing, not tidiness:
///   [`pin_needs_recompute`]'s jitter arm only fires on a PINNED window that
///   differs, so a first pin that recorded none is never revisited — an
///   un-jittered self-heal would be permanent for a schedule that explicitly asked
///   for a window.
pub(super) fn first_pin(cron: &str, resolution: &ScheduleResolution) -> EffectiveSchedule {
    match resolution {
        ScheduleResolution::Resolved {
            tz,
            ambiguity,
            jitter,
        } => EffectiveSchedule {
            tz: *tz,
            ambiguity: ambiguity.clone(),
            jitter: jitter.clone(),
            cron: cron.to_string(),
        },
        ScheduleResolution::Degraded { own_tz, own_jitter } => EffectiveSchedule {
            tz: own_tz.unwrap_or(Tz::UTC),
            ambiguity: None,
            jitter: own_jitter.clone(),
            cron: cron.to_string(),
        },
    }
}
