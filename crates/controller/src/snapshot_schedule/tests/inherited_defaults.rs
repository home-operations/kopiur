use super::*;

/// **Byte-identical regression (brief constraint).** A repository that sets ONLY
/// `scheduleDefaults.timezone` — the pre-jitter world — must behave and pin
/// EXACTLY as before: no jitter window, no `jitter` key in the pinned status,
/// and the same `next_fire` instant an un-jittered schedule produced.
#[test]
fn timezone_only_repo_default_is_byte_identical_to_the_pre_jitter_behavior() {
    let defaults = tz_defaults("Europe/Berlin");
    assert!(
        defaults.jitter.is_none(),
        "the baseline fixture must set no jitter"
    );
    // Resolution over a fleet of such repos agrees on "no jitter".
    let per_repo: Vec<Option<String>> = vec![defaults.jitter.clone(), defaults.jitter.clone()];
    assert_eq!(
        resolve_schedule_jitter(None, &per_repo),
        ScheduleJitterResolution::Agreed(None)
    );

    let eff = first_pin(CRON, &resolved_with_jitter("Europe/Berlin", None));
    // 1. No window reaches `next_fire`, so the slot is the bare cron instant.
    assert_eq!(eff.window(), None);
    let after = at(2026, 5, 24, 3, 0);
    let with_inheritance = next_fire("0 2 * * *", eff.window(), "uid-1", after, eff.tz).unwrap();
    let pre_change = next_fire(
        "0 2 * * *",
        None,
        "uid-1",
        after,
        "Europe/Berlin".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(
        with_inheritance, pre_change,
        "a timezone-only repo default must not move the fire time"
    );
    // 2. The pinned status carries a JSON `null` jitter, which a merge patch
    //    treats as "absent" — so the stored object is unchanged from today.
    let pin = eff.pin_json(with_inheritance);
    assert_eq!(pin["at"], with_inheritance.to_rfc3339());
    assert_eq!(pin["timezone"], "Europe/Berlin");
    assert_eq!(pin["jitter"], serde_json::Value::Null);
    // 3. And the pin never goes stale on its own.
    assert!(!pin_needs_recompute(
        CRON,
        PinnedSlot {
            cron: None,
            timezone: Some("Europe/Berlin"),
            jitter: None
        },
        eff.tz,
        None
    ));
}

/// The fan-out disagreement rule, asserted through BEHAVIOR (the brief): matched
/// policies' repositories that disagree on `scheduleDefaults.jitter` resolve to
/// no window, and the resulting fire time is the un-jittered one. The warn is
/// emitted by `resolve_effective_schedule`; what is load-bearing here is that no
/// arbitrary window is silently picked.
#[test]
fn disagreeing_repo_default_jitter_applies_no_jitter() {
    let disagreeing = [Some("1h".to_string()), Some("10m".to_string())];
    let resolution = resolve_schedule_jitter(None, &disagreeing);
    assert_eq!(
        resolution,
        ScheduleJitterResolution::Disagreed {
            candidates: vec!["10m".to_string(), "1h".to_string()],
        },
        "the disagreement must be reported, not silently swallowed"
    );
    let window = match resolution {
        ScheduleJitterResolution::Agreed(w) => w,
        ScheduleJitterResolution::Disagreed { .. } => None,
    };
    let eff = first_pin(CRON, &resolved_with_jitter("UTC", window.as_deref()));
    assert_eq!(eff.window(), None);
    let after = at(2026, 5, 24, 3, 0);
    assert_eq!(
        next_fire("0 2 * * *", eff.window(), "uid-1", after, Tz::UTC).unwrap(),
        next_fire("0 2 * * *", None, "uid-1", after, Tz::UTC).unwrap(),
        "a disagreement must fire exactly where no jitter fires"
    );
    // A window "1h" would have moved it — proving the assertion above has teeth.
    assert_ne!(
        next_fire(
            "0 2 * * *",
            Some(StdDuration::from_secs(3600)),
            "uid-1",
            after,
            Tz::UTC
        )
        .unwrap(),
        next_fire("0 2 * * *", None, "uid-1", after, Tz::UTC).unwrap(),
    );
}

/// The projection step the reconciler runs between "GOT the repositories" and
/// "decided the window": own wins, else the agreed default, else none — and a
/// repository that sets no `scheduleDefaults` at all reads as "no default" for
/// BOTH halves rather than disagreeing with one that sets only the other.
#[test]
fn inherited_halves_project_each_field_independently() {
    let mixed = [tz_defaults("Europe/Berlin"), jitter_defaults("30m")];
    // Timezone half: Berlin vs a repo with no default (which resolves to UTC)
    // is a genuine disagreement → UTC + the ambiguity condition.
    let (tz, ambiguity) = inherited_timezone(None, &mixed);
    assert_eq!(tz, Tz::UTC);
    assert!(ambiguity.is_some());
    // Jitter half, from the very same slice: `30m` vs no default disagrees too.
    assert!(matches!(
        inherited_jitter(None, &mixed),
        ScheduleJitterResolution::Disagreed { .. }
    ));

    // A fleet agreeing on BOTH fields resolves both cleanly.
    let agreed = [
        ScheduleDefaults {
            timezone: Some("Europe/Berlin".into()),
            jitter: Some("30m".into()),
        },
        ScheduleDefaults {
            timezone: Some("Europe/Berlin".into()),
            jitter: Some("30m".into()),
        },
    ];
    let (tz, ambiguity) = inherited_timezone(None, &agreed);
    assert_eq!(tz.name(), "Europe/Berlin");
    assert!(ambiguity.is_none());
    assert_eq!(
        inherited_jitter(None, &agreed),
        ScheduleJitterResolution::Agreed(Some("30m".into()))
    );

    // Own values short-circuit each half independently — and an own value on
    // one half must NOT suppress inheritance on the other.
    let (tz, ambiguity) = inherited_timezone(Some("America/Chicago"), &agreed);
    assert_eq!(tz.name(), "America/Chicago");
    assert!(
        ambiguity.is_none(),
        "an explicit own timezone is never ambiguous"
    );
    assert_eq!(
        inherited_jitter(None, &agreed),
        ScheduleJitterResolution::Agreed(Some("30m".into())),
        "an own TIMEZONE must not stop the jitter half from inheriting"
    );
    assert_eq!(
        inherited_jitter(Some("5m"), &agreed),
        ScheduleJitterResolution::Agreed(Some("5m".into()))
    );
}

#[test]
fn inherited_halves_with_no_matched_policies_are_utc_and_no_jitter() {
    // A selector matching nothing is a genuine resolution, not a degrade.
    let (tz, ambiguity) = inherited_timezone(None, &[]);
    assert_eq!(tz, Tz::UTC);
    assert!(ambiguity.is_none());
    assert_eq!(
        inherited_jitter(None, &[]),
        ScheduleJitterResolution::Agreed(None)
    );
    // And a single repository setting neither field resolves the same way —
    // this is the shape a pre-jitter cluster is in.
    let bare = [ScheduleDefaults::default()];
    assert_eq!(inherited_timezone(None, &bare).0, Tz::UTC);
    assert_eq!(
        inherited_jitter(None, &bare),
        ScheduleJitterResolution::Agreed(None)
    );
}

/// Own `spec.schedule.jitter` beats every repository default, and an ABSENT own
/// jitter inherits — the two halves of the resolution rule, at the kernel the
/// reconciler calls.
#[test]
fn schedule_jitter_own_wins_else_inherits_else_none() {
    let repo = [Some("1h".to_string())];
    assert_eq!(
        resolve_schedule_jitter(Some("5m"), &repo),
        ScheduleJitterResolution::Agreed(Some("5m".to_string())),
        "own jitter wins over the repo default"
    );
    assert_eq!(
        resolve_schedule_jitter(None, &repo),
        ScheduleJitterResolution::Agreed(Some("1h".to_string())),
        "absent own jitter inherits the repo default"
    );
    assert_eq!(
        resolve_schedule_jitter(None, &[None]),
        ScheduleJitterResolution::Agreed(None),
        "neither set → no jitter"
    );
    assert_eq!(
        resolve_schedule_jitter(None, &[]),
        ScheduleJitterResolution::Agreed(None),
        "no matched policies → nothing to inherit"
    );
}
