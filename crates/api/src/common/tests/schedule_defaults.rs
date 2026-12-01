use super::*;

// --- repo-level scheduleDefaults.timezone precedence (GitHub #174 item 3) ---

#[test]
fn resolve_tz_with_default_own_wins_over_repo_default() {
    assert_eq!(
        resolve_tz_with_default(Some("America/Chicago"), Some("Europe/Berlin")),
        "America/Chicago".parse::<chrono_tz::Tz>().unwrap()
    );
}

#[test]
fn resolve_tz_with_default_repo_default_fills_when_own_absent() {
    assert_eq!(
        resolve_tz_with_default(None, Some("America/New_York")),
        "America/New_York".parse::<chrono_tz::Tz>().unwrap()
    );
}

#[test]
fn resolve_tz_with_default_both_absent_is_utc() {
    assert_eq!(resolve_tz_with_default(None, None), chrono_tz::Tz::UTC);
}

#[test]
fn resolve_tz_with_default_invalid_own_falls_back_to_utc_per_resolve_tz_semantics() {
    // An unparseable own timezone falls straight back to UTC — same defensive
    // fallback as `resolve_tz` — even when a VALID repo default is present. The
    // admission webhook rejects bad names up front for both levels, so this
    // should never be observed in practice; the point is the fallback matches
    // `resolve_tz`'s existing (own-only) semantics, not a secondary retry.
    assert_eq!(
        resolve_tz_with_default(Some("America/Chicgo"), Some("Europe/Berlin")),
        chrono_tz::Tz::UTC
    );
}

#[test]
fn resolve_tz_with_default_invalid_repo_default_with_no_own_is_utc() {
    assert_eq!(
        resolve_tz_with_default(None, Some("Not/AZone")),
        chrono_tz::Tz::UTC
    );
}

#[test]
fn effective_timezone_own_wins_without_lookups() {
    // Own timezone is authoritative; matched-policy defaults are never consulted.
    let (tz, amb) = effective_timezone(
        Some("America/Los_Angeles"),
        &[Some("Europe/Berlin".to_string())],
    );
    assert_eq!(tz.name(), "America/Los_Angeles");
    assert!(amb.is_none());
}

#[test]
fn effective_timezone_unset_single_agreeing_default() {
    let defs = [Some("America/New_York".to_string())];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz.name(), "America/New_York");
    assert!(amb.is_none());
}

#[test]
fn effective_timezone_unset_multiple_agreeing_defaults() {
    let defs = [
        Some("Europe/Berlin".to_string()),
        Some("Europe/Berlin".to_string()),
        Some("Europe/Berlin".to_string()),
    ];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz.name(), "Europe/Berlin");
    assert!(amb.is_none());
}

#[test]
fn effective_timezone_unset_disagreeing_defaults_is_utc_with_ambiguity() {
    let defs = [
        Some("Europe/Berlin".to_string()),
        Some("America/Chicago".to_string()),
    ];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    let amb = amb.expect("disagreeing defaults must surface an ambiguity signal");
    // Candidates are the distinct zones, sorted by IANA name.
    assert_eq!(amb.candidates, ["America/Chicago", "Europe/Berlin"]);
}

#[test]
fn effective_timezone_unset_mix_of_default_and_none_is_ambiguous() {
    // A repo with no default resolves to UTC, so "a zone" vs "no default" is a
    // genuine disagreement — reported, not silently one-sided.
    let defs = [Some("Europe/Berlin".to_string()), None];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    let amb = amb.expect("a zone mixed with no-default must be ambiguous");
    assert_eq!(amb.candidates, ["Europe/Berlin", "UTC"]);
}

#[test]
fn effective_timezone_unset_no_policies_is_utc() {
    let (tz, amb) = effective_timezone(None, &[]);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    assert!(amb.is_none());
}

#[test]
fn effective_timezone_unset_all_repos_without_default_agree_on_utc() {
    // Several matched policies, none of whose repos set a default → all UTC → agree.
    let defs = [None, None];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    assert!(amb.is_none());
}

#[test]
fn effective_timezone_unset_invalid_default_falls_back_to_utc() {
    // An unparseable repo default resolves to UTC (resolve_tz semantics). Two invalid
    // strings both collapse to UTC and therefore agree.
    let defs = [
        Some("Not/AZone".to_string()),
        Some("Also/Bogus".to_string()),
    ];
    let (tz, amb) = effective_timezone(None, &defs);
    assert_eq!(tz, chrono_tz::Tz::UTC);
    assert!(amb.is_none());
}

// --- scheduleDefaults.jitter inheritance ---

#[test]
fn effective_jitter_prefers_own_then_repo_default() {
    // Own wins outright, even when the repo sets a different window.
    assert_eq!(
        effective_jitter(Some("5m"), Some("1h")).as_deref(),
        Some("5m")
    );
    // Absent own inherits the repository default.
    assert_eq!(effective_jitter(None, Some("1h")).as_deref(), Some("1h"));
    // Own with no repo default is still own.
    assert_eq!(effective_jitter(Some("5m"), None).as_deref(), Some("5m"));
    // Neither level sets one → no jitter (there is no built-in default window).
    assert_eq!(effective_jitter(None, None), None);
}

#[test]
fn effective_schedule_jitter_fans_out_like_effective_timezone() {
    // Own wins, no lookups — matched policies are irrelevant.
    assert_eq!(
        effective_schedule_jitter(Some("5m"), &[Some("1h".into()), None]).as_deref(),
        Some("5m")
    );
    // No matched policies → nothing to inherit.
    assert_eq!(effective_schedule_jitter(None, &[]), None);
    // One matched policy: a single policyRef can never disagree with itself.
    assert_eq!(
        effective_schedule_jitter(None, &[Some("1h".into())]).as_deref(),
        Some("1h")
    );
    // Several matched policies, all agreeing → that window.
    let agree = [Some("1h".into()), Some("1h".into()), Some("1h".into())];
    assert_eq!(
        effective_schedule_jitter(None, &agree).as_deref(),
        Some("1h")
    );
    // All agreeing on "no default" is agreement too, resolving to no jitter.
    assert_eq!(effective_schedule_jitter(None, &[None, None]), None);
    // Disagreement → no jitter. Mixing a window with "no default" IS a
    // disagreement, same as effective_timezone treats it.
    assert_eq!(
        effective_schedule_jitter(None, &[Some("1h".into()), None]),
        None
    );
    assert_eq!(
        effective_schedule_jitter(None, &[Some("1h".into()), Some("30m".into())]),
        None
    );
}

#[test]
fn resolve_schedule_jitter_reports_the_disagreement_effective_jitter_swallows() {
    // The whole reason the enum exists: `effective_schedule_jitter` maps BOTH of
    // these to `None`, so a caller that wants to warn cannot tell them apart.
    assert_eq!(
        effective_schedule_jitter(None, &[None, None]),
        effective_schedule_jitter(None, &[Some("1h".into()), Some("30m".into())]),
    );
    // The resolver keeps them distinct.
    assert_eq!(
        resolve_schedule_jitter(None, &[None, None]),
        ScheduleJitterResolution::Agreed(None),
        "unanimous 'no default' is agreement, not a disagreement"
    );
    assert_eq!(
        resolve_schedule_jitter(None, &[Some("1h".into()), Some("30m".into())]),
        ScheduleJitterResolution::Disagreed {
            candidates: vec!["1h".into(), "30m".into()],
        },
    );
    // Mixing a window with "no default" is a genuine disagreement, and the absent
    // side is named so the log message is actionable.
    assert_eq!(
        resolve_schedule_jitter(None, &[Some("1h".into()), None]),
        ScheduleJitterResolution::Disagreed {
            candidates: vec!["(none)".into(), "1h".into()],
        },
    );
}

#[test]
fn resolve_schedule_jitter_agrees_wherever_effective_schedule_jitter_returns_a_window() {
    // Own wins, no lookups.
    assert_eq!(
        resolve_schedule_jitter(Some("5m"), &[Some("1h".into()), None]),
        ScheduleJitterResolution::Agreed(Some("5m".into())),
    );
    // No matched policies → nothing to inherit.
    assert_eq!(
        resolve_schedule_jitter(None, &[]),
        ScheduleJitterResolution::Agreed(None)
    );
    // A single policyRef can never disagree with itself.
    assert_eq!(
        resolve_schedule_jitter(None, &[Some("1h".into())]),
        ScheduleJitterResolution::Agreed(Some("1h".into())),
    );
    // Several matched policies, all agreeing.
    let agree = [Some("1h".into()), Some("1h".into()), Some("1h".into())];
    assert_eq!(
        resolve_schedule_jitter(None, &agree),
        ScheduleJitterResolution::Agreed(Some("1h".into())),
    );
}

#[test]
fn effective_schedule_jitter_delegates_to_the_resolver() {
    // The `Option`-returning function must stay a pure projection of the enum, so
    // the two can never drift apart on a case.
    let cases: [&[Option<String>]; 6] = [
        &[],
        &[None],
        &[Some("1h".into())],
        &[Some("1h".into()), Some("1h".into())],
        &[Some("1h".into()), None],
        &[Some("1h".into()), Some("30m".into())],
    ];
    for own in [None, Some("5m")] {
        for candidates in cases {
            let projected = match resolve_schedule_jitter(own, candidates) {
                ScheduleJitterResolution::Agreed(w) => w,
                ScheduleJitterResolution::Disagreed { .. } => None,
            };
            assert_eq!(
                effective_schedule_jitter(own, candidates),
                projected,
                "own={own:?} candidates={candidates:?}"
            );
        }
    }
}
