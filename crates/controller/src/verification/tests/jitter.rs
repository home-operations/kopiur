use super::*;

#[test]
fn slot_for_inherits_the_repo_default_jitter_for_both_tiers() {
    let after = jitter_after();
    // One `CronSpec` shape drives both tiers, so a single pair of assertions
    // covers quick and deep; the seed is the only thing that differs and it is
    // held constant here.
    for seed in ["policy-uid-quick", "policy-uid-deep"] {
        let bare = slot_for(seed, &cron_spec("0 5 * * *", None), after, None).unwrap();
        let inherited = slot_for(
            seed,
            &cron_spec("0 5 * * *", None),
            after,
            Some(&jitter_defaults("1h")),
        )
        .unwrap();
        assert_ne!(
            inherited, bare,
            "an inherited window must actually spread the slot ({seed})"
        );
        assert_eq!(
            inherited,
            slot_for(seed, &cron_spec("0 5 * * *", Some("1h")), after, None).unwrap(),
            "inheritance must resolve to the same window as setting it directly ({seed})"
        );
    }
}

#[test]
fn slot_for_own_jitter_wins_over_the_repo_default() {
    let after = jitter_after();
    let spec = cron_spec("0 5 * * *", Some("1h"));
    assert_eq!(
        slot_for("seed", &spec, after, Some(&jitter_defaults("10m"))).unwrap(),
        slot_for("seed", &spec, after, None).unwrap(),
        "an own per-cron jitter must ignore the repo default entirely"
    );
}

#[test]
fn slot_for_with_neither_jitter_is_the_bare_cron_slot() {
    let after = jitter_after();
    let spec = cron_spec("0 5 * * *", None);
    let slot = slot_for("seed", &spec, after, None).unwrap();
    assert_eq!(slot.to_rfc3339(), "2026-06-09T05:00:00+00:00");
    // Byte-identical regression: a timezone-only repo default is the
    // pre-jitter world and must not move the slot.
    assert_eq!(
        slot_for("seed", &spec, after, Some(&tz_defaults("UTC"))).unwrap(),
        slot
    );
}

#[test]
fn due_tier_honors_an_inherited_jitter_window() {
    // The wiring, through the public entry point: at 05:15 the un-jittered
    // 05:00 slot is due, but a 1h inherited window pushes this seed's slot past
    // `now` — so the tier is NOT yet due. (The offset for this seed/slot is
    // asserted to be >15m by the first assertion pair, which is what makes the
    // second one meaningful.)
    let now = DateTime::parse_from_rfc3339("2026-06-09T05:15:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let last_verified = Some(now - chrono::Duration::hours(6));
    let v = verification(Some("0 5 * * *"), None);
    assert!(
        due_tier(&v, "seed", last_verified, now, None, true).is_some(),
        "un-jittered: 05:00 has passed"
    );
    let jittered = slot_for(
        "seed",
        &cron_spec("0 5 * * *", None),
        now - chrono::Duration::hours(6),
        Some(&jitter_defaults("1h")),
    )
    .unwrap();
    assert!(
        jittered > now,
        "fixture precondition: this seed's 1h offset must exceed 15m (got {jittered})"
    );
    assert!(
        due_tier(
            &v,
            "seed",
            last_verified,
            now,
            Some(&jitter_defaults("1h")),
            true
        )
        .is_none(),
        "an inherited jitter window must move the tier's due decision"
    );
}
