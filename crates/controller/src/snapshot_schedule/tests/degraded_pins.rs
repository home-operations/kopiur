use super::*;

#[test]
fn multi_repo_policy_disagreeing_repo_defaults_resolve_utc_with_ambiguity() {
    use kopiur_api::common::effective_timezone;
    // #368 audit M9: ONE policy, two repositories, disagreeing
    // `scheduleDefaults.timezone`. `policy_repo_timezone_default` now
    // contributes one entry per member, and those entries flow through the
    // SAME agree-or-UTC kernel as cross-policy defaults — so the outcome
    // is deterministic UTC plus the ambiguity that drives the existing
    // `TimezoneDefaultAmbiguous` warning condition.
    let per_repo = [
        Some("Europe/Berlin".to_string()),
        Some("America/Chicago".to_string()),
    ];
    let (tz, amb) = effective_timezone(None, &per_repo);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    assert!(
        amb.is_some(),
        "within-policy disagreement must surface the warning ambiguity"
    );
    // All members agree → that value, no warning.
    let agree = [
        Some("Europe/Berlin".to_string()),
        Some("Europe/Berlin".to_string()),
    ];
    let (tz, amb) = effective_timezone(None, &agree);
    assert_eq!(tz.name(), "Europe/Berlin");
    assert!(amb.is_none());
}

/// A degraded pass for a schedule that set the halves named here itself.
fn degraded_own(tz: Option<&str>, jitter: Option<&str>) -> ScheduleResolution {
    ScheduleResolution::Degraded {
        own_tz: tz.map(|t| t.parse().unwrap()),
        own_jitter: jitter.map(str::to_string),
    }
}

#[test]
fn degraded_keeps_established_non_utc_pin() {
    // REGRESSION (reviewer's flap concern): an established Europe/Berlin pin must
    // NOT be invalidated when timezone resolution degrades (a transient referent
    // failure). On the old `(Tz::UTC, None)`-on-failure code the caller could not
    // tell this from a resolved UTC, so `pin_needs_recompute(Some("Europe/Berlin"),
    // UTC)` fired and rewrote the pin to UTC timing — then flapped back on recovery.
    let (eff, needs_recompute) =
        resolve_pinned_slot(CRON, pinned_tz_only("Europe/Berlin"), &degraded_inherited());
    assert!(!needs_recompute, "degrade must never invalidate a live pin");
    // The pin's own recorded zone stays in effect for this reconcile (no flap).
    assert_eq!(eff.tz.name(), "Europe/Berlin");
    assert!(eff.ambiguity.is_none());
}

#[test]
fn degraded_keeps_the_established_pins_jitter_window_too() {
    // The jitter half of the same invariant: a repo GET blip must not silently
    // drop an inherited window and re-pin the slot un-jittered.
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("Europe/Berlin"),
        jitter: Some("30m"),
    };
    let (eff, needs_recompute) = resolve_pinned_slot(CRON, pinned, &degraded_inherited());
    assert!(!needs_recompute, "degrade must never invalidate a live pin");
    assert_eq!(eff.tz.name(), "Europe/Berlin");
    assert_eq!(eff.jitter.as_deref(), Some("30m"));
    assert_eq!(eff.window(), Some(StdDuration::from_secs(1800)));
    // And it re-pins the SAME values it read, so a degraded pass that happens to
    // write status (a Fire, say) cannot rewrite the pin's timing inputs.
    let pin = eff.pin_json(at(2026, 5, 24, 2, 0));
    assert_eq!(pin["timezone"], "Europe/Berlin");
    assert_eq!(pin["jitter"], "30m");
}

#[test]
fn resolved_differing_zone_invalidates_established_pin() {
    // A genuine resolution to a different zone still recomputes (the pin is stale).
    let (eff, needs_recompute) =
        resolve_pinned_slot(CRON, pinned_tz_only("UTC"), &resolved("Europe/Berlin"));
    assert!(needs_recompute);
    assert_eq!(eff.tz.name(), "Europe/Berlin");
    // Same zone resolved → no churn.
    let (_eff, again) = resolve_pinned_slot(
        CRON,
        pinned_tz_only("Europe/Berlin"),
        &resolved("Europe/Berlin"),
    );
    assert!(!again);
}

#[test]
fn a_changed_repo_default_jitter_invalidates_the_pin_and_re_pins_the_new_window() {
    // The end-to-end pin-invalidation contract for the jitter half: pinned at
    // 10m, the repository's `scheduleDefaults.jitter` is edited to 30m, the pin
    // is stale, and the value written back is the NEW window (not the old one).
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("10m"),
    };
    let (eff, needs_recompute) =
        resolve_pinned_slot(CRON, pinned, &resolved_with_jitter("UTC", Some("30m")));
    assert!(needs_recompute, "the inherited window changed");
    assert_eq!(eff.jitter.as_deref(), Some("30m"));
    assert_eq!(eff.window(), Some(StdDuration::from_secs(1800)));
    assert_eq!(eff.pin_json(at(2026, 5, 24, 2, 0))["jitter"], "30m");

    // ...and the re-pinned state is stable (no churn on the next pass).
    let repinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("30m"),
    };
    let (_eff, again) =
        resolve_pinned_slot(CRON, repinned, &resolved_with_jitter("UTC", Some("30m")));
    assert!(!again, "must stabilize after the one re-pin");
}

#[test]
fn a_removed_repo_default_jitter_re_pins_with_the_window_cleared() {
    // Dropping `scheduleDefaults.jitter` must clear the recorded window, not
    // leave a stale one behind to invalidate every future pin forever.
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("10m"),
    };
    let (eff, needs_recompute) = resolve_pinned_slot(CRON, pinned, &resolved("UTC"));
    assert!(needs_recompute);
    assert!(eff.jitter.is_none());
    assert_eq!(eff.window(), None);
    // JSON `null` under a merge patch DELETES the recorded window.
    assert_eq!(
        eff.pin_json(at(2026, 5, 24, 2, 0))["jitter"],
        serde_json::Value::Null
    );
}

#[test]
fn first_pin_degrade_then_recover_recomputes_exactly_once() {
    // (1) First reconcile while degraded: self-heal by pinning UTC now.
    let eff0 = first_pin(CRON, &degraded_inherited());
    assert_eq!(eff0.tz.name(), "UTC");
    assert!(eff0.ambiguity.is_none());
    assert!(eff0.jitter.is_none(), "degraded self-heal pins no jitter");
    let pinned_tz = eff0.tz.name().to_string(); // recorded on the pin = "UTC"

    // (2) Referents recover and resolve to the inherited Europe/Berlin: the
    // pinned-slot branch recomputes exactly once (UTC != Europe/Berlin).
    let (eff1, recompute1) =
        resolve_pinned_slot(CRON, pinned_tz_only(&pinned_tz), &resolved("Europe/Berlin"));
    assert!(
        recompute1,
        "recovery must recompute the UTC self-heal pin once"
    );
    assert_eq!(eff1.tz.name(), "Europe/Berlin");
    let pinned_tz = eff1.tz.name().to_string(); // re-pinned as Europe/Berlin

    // (3) Steady state: the same resolution no longer recomputes (stabilizes).
    let (_eff2, recompute2) =
        resolve_pinned_slot(CRON, pinned_tz_only(&pinned_tz), &resolved("Europe/Berlin"));
    assert!(
        !recompute2,
        "must stabilize — no repeated churn after recovery"
    );
}

/// **REGRESSION for the lookup this task introduced.** Resolving the jitter half
/// now requires referent reads even when `spec.schedule.timezone` IS set — so a
/// missing/unreadable policy can degrade a pass that previously never could. The
/// explicitly-written zone must survive that: it needed no lookup.
#[test]
fn a_degraded_pass_keeps_an_explicitly_set_own_timezone() {
    let chicago: Tz = "America/Chicago".parse().unwrap();
    let degraded = degraded_own(Some("America/Chicago"), None);
    // First pin: the user's zone, NOT the UTC self-heal.
    let eff = first_pin(CRON, &degraded);
    assert_eq!(eff.tz, chicago);
    assert!(eff.jitter.is_none(), "the inherited half is still unknown");

    // Established pin in the same zone: nothing changed, no churn.
    let (eff, recompute) = resolve_pinned_slot(CRON, pinned_tz_only("America/Chicago"), &degraded);
    assert_eq!(eff.tz, chicago);
    assert!(!recompute);

    // An explicit timezone EDIT still invalidates the pin while degraded —
    // exactly as it did before this half needed lookups at all.
    let (eff, recompute) = resolve_pinned_slot(CRON, pinned_tz_only("UTC"), &degraded);
    assert!(
        recompute,
        "an own-timezone edit must not wait on an unrelated referent"
    );
    assert_eq!(eff.tz, chicago);
}

/// **REGRESSION, the jitter mirror — and the sharper half.** A schedule that sets
/// `spec.schedule.jitter` but NOT `timezone` still needs referent reads (for the
/// timezone half), so a routine GitOps bundle-apply ordering — policy/repository
/// momentarily absent — degrades its FIRST pin.
///
/// If that first pin recorded no window, nothing ever puts one back:
/// `pin_needs_recompute`'s jitter arm is `is_some_and` on the PINNED side, so an
/// absent recorded window is "unchanged" forever. The schedule would fire
/// un-jittered permanently — the exact stampede jitter exists to prevent — while
/// every object involved looks healthy.
#[test]
fn a_degraded_first_pin_keeps_an_explicitly_set_own_jitter() {
    let degraded = degraded_own(None, Some("10m"));
    let eff = first_pin(CRON, &degraded);
    assert_eq!(
        eff.jitter.as_deref(),
        Some("10m"),
        "an own window needs no lookup, so a degraded pass must still pin it"
    );
    assert_eq!(eff.window(), Some(StdDuration::from_secs(600)));
    assert_eq!(
        eff.tz,
        Tz::UTC,
        "the INHERITED half still self-heals to UTC"
    );
    // The pin actually written carries the window — this is what makes the
    // recovery below a no-op instead of a permanent un-jittered slot.
    assert_eq!(eff.pin_json(at(2026, 5, 24, 2, 0))["jitter"], "10m");
}

#[test]
fn a_degraded_first_pin_with_own_jitter_recovers_without_churn() {
    // (1) Degraded first pin records the own window.
    let eff0 = first_pin(CRON, &degraded_own(None, Some("10m")));
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some(eff0.tz.name()),
        jitter: eff0.jitter.as_deref(),
    };

    // (2) Referents recover. Own jitter still wins, so the resolved window is the
    // same one already pinned: the jitter half contributes NO recompute.
    let (eff1, recompute) =
        resolve_pinned_slot(CRON, pinned, &resolved_with_jitter("UTC", Some("10m")));
    assert!(!recompute, "the pinned window already matches — no churn");
    assert_eq!(eff1.jitter.as_deref(), Some("10m"));

    // (3) And when the inherited TIMEZONE half also recovers to something else,
    // the one recompute it drives re-pins the window unchanged rather than
    // dropping it.
    let (eff2, recompute) = resolve_pinned_slot(
        CRON,
        pinned,
        &resolved_with_jitter("Europe/Berlin", Some("10m")),
    );
    assert!(recompute, "driven by the recovered timezone");
    assert_eq!(eff2.tz.name(), "Europe/Berlin");
    assert_eq!(eff2.jitter.as_deref(), Some("10m"));
}

#[test]
fn a_degraded_pass_keeps_an_explicitly_set_own_jitter_on_an_established_pin() {
    // The established-pin mirror: an own-jitter EDIT still invalidates while
    // degraded (it needed no lookup), and the re-pin records the NEW window.
    let degraded = degraded_own(None, Some("10m"));
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("30m"),
    };
    let (eff, recompute) = resolve_pinned_slot(CRON, pinned, &degraded);
    assert!(
        recompute,
        "an own-jitter edit must not wait on an unrelated referent"
    );
    assert_eq!(eff.jitter.as_deref(), Some("10m"));
    // Unchanged own jitter → no churn.
    let same = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("10m"),
    };
    let (_eff, recompute) = resolve_pinned_slot(CRON, same, &degraded);
    assert!(!recompute);
}

/// Both halves at once, degraded: each is authoritative, and the timezone half
/// no longer self-heals to UTC because it was explicitly set.
#[test]
fn a_degraded_pass_keeps_both_explicitly_set_halves() {
    let eff = first_pin(CRON, &degraded_own(Some("America/Chicago"), Some("10m")));
    assert_eq!(eff.tz.name(), "America/Chicago");
    assert_eq!(eff.jitter.as_deref(), Some("10m"));
    let pin = eff.pin_json(at(2026, 5, 24, 2, 0));
    assert_eq!(pin["timezone"], "America/Chicago");
    assert_eq!(pin["jitter"], "10m");
}

#[test]
fn a_degraded_pass_never_recomputes_for_the_inherited_jitter_half() {
    // Even with an own timezone driving a recompute, the pinned WINDOW is
    // carried through untouched — a degraded pass knows nothing about it.
    let degraded = degraded_own(Some("America/Chicago"), None);
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("30m"),
    };
    let (eff, recompute) = resolve_pinned_slot(CRON, pinned, &degraded);
    assert!(recompute, "driven by the own-timezone change");
    assert_eq!(
        eff.jitter.as_deref(),
        Some("30m"),
        "the re-pin must carry the pin's own window, not drop it to none"
    );
    // And with no own timezone there is nothing left to recompute at all.
    let (eff, recompute) = resolve_pinned_slot(CRON, pinned, &degraded_inherited());
    assert!(!recompute);
    assert_eq!(eff.jitter.as_deref(), Some("30m"));
    assert_eq!(eff.tz, Tz::UTC, "from the pin's own recorded zone");
}

#[test]
fn first_pin_resolved_pins_that_zone() {
    let eff = first_pin(CRON, &resolved("America/Chicago"));
    assert_eq!(eff.tz.name(), "America/Chicago");
}

#[test]
fn first_pin_resolved_pins_the_inherited_jitter_window() {
    let eff = first_pin(CRON, &resolved_with_jitter("America/Chicago", Some("15m")));
    assert_eq!(eff.tz.name(), "America/Chicago");
    assert_eq!(eff.jitter.as_deref(), Some("15m"));
    assert_eq!(eff.window(), Some(StdDuration::from_secs(900)));
}
