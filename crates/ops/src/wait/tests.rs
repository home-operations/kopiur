use super::*;

#[test]
fn humanize_picks_the_largest_exact_unit() {
    assert_eq!(humanize(Duration::from_secs(90)), "90s");
    assert_eq!(humanize(Duration::from_secs(1800)), "30m");
    assert_eq!(humanize(Duration::from_secs(7200)), "2h");
}
