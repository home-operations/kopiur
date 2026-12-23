//! #892: a compound jitter (`2h30m`) reaches the scheduler as the window it
//! spells, 9000 seconds — not as "unparsable, so no jitter".

use super::*;

use kopiur_api::common::CronSpec;

fn spec(jitter: Option<&str>) -> CronSpec {
    CronSpec {
        cron: "0 2 * * *".into(),
        jitter: jitter.map(str::to_string),
        timezone: None,
    }
}

#[test]
fn a_compound_jitter_is_a_9000_second_window() {
    let after = Utc.with_ymd_and_hms(2026, 6, 9, 0, 0, 0).unwrap();
    let bare = cron_spec_slot("uid", &spec(None), None, after, None).expect("slot");
    assert_eq!(bare, Utc.with_ymd_and_hms(2026, 6, 9, 2, 0, 0).unwrap());

    // The window is exactly 9000s: the slot is the one `next_fire` computes
    // for that window, and the same one every other spelling of 9000s gives.
    let window = StdDuration::from_secs(9000);
    assert_eq!(kopiur_api::parse_go_duration("2h30m"), Some(window));
    let want = next_fire("0 2 * * *", Some(window), "uid", after, Tz::UTC).expect("slot");
    for spelling in ["2h30m", "150m", "9000s", "1h90m", "2h29m60s"] {
        let got = cron_spec_slot("uid", &spec(Some(spelling)), None, after, None).expect("slot");
        assert_eq!(got, want, "{spelling}");
    }
    // The offset is the deterministic one for (seed, slot, 9000s), inside the
    // window, and for this seed not zero: the jitter really is applied.
    let offset = kopiur_api::jitter::offset("uid", bare.timestamp(), window);
    assert_eq!(want - bare, chrono::Duration::from_std(offset).unwrap());
    assert!(offset < window);
    assert_ne!(
        offset,
        StdDuration::ZERO,
        "pick a seed with a non-zero offset"
    );
    // A window an hour shorter is a different slot, so it is not the `2h`
    // prefix alone that was read.
    let two_hours = cron_spec_slot("uid", &spec(Some("2h")), None, after, None).expect("slot");
    assert_ne!(two_hours, want);

    // The repository default cascades the same way.
    let defaults = ScheduleDefaults {
        jitter: Some("2h30m".into()),
        timezone: None,
    };
    assert_eq!(
        cron_spec_slot("uid", &spec(None), None, after, Some(&defaults)).expect("slot"),
        want
    );
}
