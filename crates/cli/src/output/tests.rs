use super::*;
use chrono::TimeZone;

#[test]
fn table_pads_columns_and_strips_trailing_space() {
    let mut t = Table::new(vec!["NAME", "PHASE"]);
    t.push(vec!["a-very-long-name".into(), "Running".into()]);
    t.push(vec!["b".into(), "Succeeded".into()]);
    let rendered = t.render();
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines[0], "NAME              PHASE");
    assert_eq!(lines[1], "a-very-long-name  Running");
    assert_eq!(lines[2], "b                 Succeeded");
    assert!(lines.iter().all(|l| !l.ends_with(' ')));
}

#[test]
fn human_age_matches_kubectl_style() {
    let now = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
    let at = |secs: i64| now - chrono::Duration::seconds(secs);
    assert_eq!(human_age(at(42), now), "42s");
    assert_eq!(human_age(at(119), now), "119s");
    assert_eq!(human_age(at(120), now), "2m");
    assert_eq!(human_age(at(3 * 3600), now), "3h");
    assert_eq!(human_age(at(40 * 3600), now), "40h");
    assert_eq!(human_age(at(3 * 86400), now), "3d");
    assert_eq!(human_age(at(800 * 86400), now), "2y");
    // A clock-skewed future timestamp clamps to 0s rather than going negative.
    assert_eq!(human_age(now + chrono::Duration::seconds(30), now), "0s");
}
