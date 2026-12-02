use super::*;

/// The wait-timeout message renders through the shared
/// `kopiur_api::render_go_duration` (formerly a private `humanize` copy).
#[test]
fn timeout_rendering_picks_the_largest_exact_unit() {
    use kopiur_api::render_go_duration;
    assert_eq!(render_go_duration(Duration::from_secs(90)), "90s");
    assert_eq!(render_go_duration(Duration::from_secs(1800)), "30m");
    assert_eq!(render_go_duration(Duration::from_secs(7200)), "2h");
    // render_go_duration_zero_is_0s: zero never renders as `0h`/`0m`.
    assert_eq!(render_go_duration(Duration::ZERO), "0s");
}
