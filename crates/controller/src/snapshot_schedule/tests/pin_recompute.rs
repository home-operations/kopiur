use super::*;

#[test]
fn pin_recompute_only_when_recorded_zone_differs() {
    // Differing recorded zone → recompute (the pin is stale).
    assert!(pin_needs_recompute(
        CRON,
        pinned_tz_only("America/Chicago"),
        Tz::UTC,
        None
    ));
    assert!(pin_needs_recompute(
        CRON,
        pinned_tz_only("UTC"),
        "Europe/Berlin".parse().unwrap(),
        None
    ));
}

#[test]
fn pin_recompute_equal_zone_keeps_pin_no_churn() {
    // Determinism guard: identical zones never recompute (no jitter churn).
    assert!(!pin_needs_recompute(
        CRON,
        pinned_tz_only("UTC"),
        Tz::UTC,
        None
    ));
    assert!(!pin_needs_recompute(
        CRON,
        pinned_tz_only("America/Chicago"),
        "America/Chicago".parse().unwrap(),
        None
    ));
}

#[test]
fn pin_recompute_legacy_absent_zone_keeps_pin() {
    // A legacy pin (no recorded zone) is treated as unchanged — no upgrade churn.
    assert!(!pin_needs_recompute(
        CRON,
        PinnedSlot::default(),
        Tz::UTC,
        None
    ));
    assert!(!pin_needs_recompute(
        CRON,
        PinnedSlot::default(),
        "Pacific/Kiritimati".parse().unwrap(),
        None
    ));
}

#[test]
fn pin_recompute_when_the_recorded_jitter_window_differs() {
    // A repo `scheduleDefaults.jitter` edit changes the inherited window with no
    // edit to the SnapshotSchedule at all — the pin must go stale, or the change
    // would only take effect an arbitrary slot later.
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("10m"),
    };
    assert!(
        pin_needs_recompute(CRON, pinned, Tz::UTC, Some("30m")),
        "a widened repo default must invalidate the pin"
    );
    assert!(
        pin_needs_recompute(CRON, pinned, Tz::UTC, None),
        "a REMOVED repo default must invalidate the pin too"
    );
    assert!(
        !pin_needs_recompute(CRON, pinned, Tz::UTC, Some("10m")),
        "the unchanged window is the steady state — never recompute"
    );
}

#[test]
fn pin_recompute_compares_the_parsed_window_not_the_spelling() {
    // `60m` and `1h` are the same window; a recompute here would be pure churn
    // AND can skip a slot (it re-anchors `next_fire` at `now`).
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("60m"),
    };
    assert!(!pin_needs_recompute(CRON, pinned, Tz::UTC, Some("1h")));
}

#[test]
fn pin_recompute_absent_recorded_jitter_keeps_pin() {
    // Upgrade-churn rule, jitter half: a pin written before the field existed
    // records no window, so an inherited window must NOT retroactively
    // invalidate every pin in the cluster on the operator upgrade. It is picked
    // up at the next natural re-pin (fire / expiry).
    assert!(!pin_needs_recompute(
        CRON,
        pinned_tz_only("UTC"),
        Tz::UTC,
        Some("30m")
    ));
    assert!(!pin_needs_recompute(
        CRON,
        PinnedSlot::default(),
        Tz::UTC,
        Some("30m")
    ));
}

#[test]
fn pin_recompute_when_the_recorded_cron_differs() {
    // #545: a `spec.schedule.cron` edit must invalidate the pin, or the OLD
    // expression's slot fires one more time.
    let pinned = PinnedSlot {
        timezone: Some("UTC"),
        jitter: None,
        cron: Some("0 3 * * *"),
    };
    assert!(pin_needs_recompute("0 4 * * *", pinned, Tz::UTC, None));
    assert!(!pin_needs_recompute("0 3 * * *", pinned, Tz::UTC, None));
}

#[test]
fn pin_recompute_absent_recorded_cron_keeps_pin() {
    // A pin with no recorded cron is "unchanged", NOT "recompute". Helm does
    // not upgrade `crds/`, so an apiserver serving the old schema PRUNES
    // `nextSchedule.cron` from every pin we write. If absent meant
    // "recompute", each reconcile would re-pin forward and the schedule
    // would never fire.
    assert!(!pin_needs_recompute(
        "0 4 * * *",
        PinnedSlot::default(),
        Tz::UTC,
        None
    ));
    assert!(!pin_needs_recompute(
        "*/5 * * * *",
        pinned_tz_only("UTC"),
        Tz::UTC,
        None
    ));
}

#[test]
fn pin_recompute_ignores_a_whitespace_respelling_of_the_cron() {
    let pinned = PinnedSlot {
        timezone: Some("UTC"),
        jitter: None,
        cron: Some("0 3 * * *"),
    };
    assert!(!pin_needs_recompute("0  3 *\t* * ", pinned, Tz::UTC, None));
    assert!(!pin_needs_recompute(" 0 3 * * *", pinned, Tz::UTC, None));
}

#[test]
fn a_degraded_pass_still_recomputes_on_a_cron_edit() {
    // The cron is the schedule's OWN value — no referent lookup is involved —
    // so a degraded pass (repository unreadable) must still see the edit.
    let pinned = PinnedSlot {
        timezone: Some("Europe/Berlin"),
        jitter: Some("10m"),
        cron: Some("0 3 * * *"),
    };
    let (eff, recompute) = resolve_pinned_slot("0 4 * * *", pinned, &degraded_inherited());
    assert!(
        recompute,
        "a cron edit must invalidate even a degraded pass"
    );
    // The inherited halves still hold at the pin's recorded values.
    assert_eq!(eff.tz.name(), "Europe/Berlin");
    assert_eq!(eff.jitter.as_deref(), Some("10m"));
    assert_eq!(eff.pin_json(at(2026, 5, 24, 4, 0))["cron"], "0 4 * * *");
    // Unchanged cron + degraded = keep the pin.
    let (_eff, recompute) = resolve_pinned_slot("0 3 * * *", pinned, &degraded_inherited());
    assert!(!recompute);
}

#[test]
fn every_pin_records_the_cron_it_was_computed_from() {
    let eff = first_pin("15 2 * * *", &resolved("UTC"));
    assert_eq!(eff.pin_json(at(2026, 5, 24, 2, 15))["cron"], "15 2 * * *");
    let eff = first_pin("15 2 * * *", &degraded_inherited());
    assert_eq!(eff.pin_json(at(2026, 5, 24, 2, 15))["cron"], "15 2 * * *");
}

#[test]
fn pin_recompute_is_the_or_of_both_timing_inputs() {
    // Either input alone invalidates; neither leaves the pin alone. Stated as a
    // truth table so a third timing input can't be added and silently ignored.
    let pinned = PinnedSlot {
        cron: None,
        timezone: Some("UTC"),
        jitter: Some("10m"),
    };
    let berlin: Tz = "Europe/Berlin".parse().unwrap();
    assert!(!pin_needs_recompute(CRON, pinned, Tz::UTC, Some("10m")));
    assert!(pin_needs_recompute(CRON, pinned, berlin, Some("10m")));
    assert!(pin_needs_recompute(CRON, pinned, Tz::UTC, Some("20m")));
    assert!(pin_needs_recompute(CRON, pinned, berlin, Some("20m")));
}
