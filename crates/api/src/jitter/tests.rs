use super::*;

const MAX: Duration = Duration::from_secs(1800); // 30m

#[test]
fn offset_is_deterministic_across_calls() {
    for seed in ["uid-a", "uid-b", "00000000-1111-2222", "schedule/billing"] {
        let a = offset(seed, 1_700_000_000, MAX);
        let b = offset(seed, 1_700_000_000, MAX);
        assert_eq!(a, b, "same (seed, slot, max) must give identical offset");
    }
}

#[test]
fn offset_is_always_within_range() {
    for slot in 0..2000i64 {
        let o = offset("some-uid", slot * 37, MAX);
        assert!(o < MAX, "offset {o:?} must be < max {MAX:?}");
    }
}

#[test]
fn offset_zero_max_is_zero() {
    assert_eq!(offset("uid", 123, Duration::ZERO), Duration::ZERO);
}

#[test]
fn offset_spreads_across_seeds_not_all_identical() {
    let slot = 1_700_000_000;
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..500 {
        let seed = format!("uid-{i}");
        seen.insert(offset(&seed, slot, MAX).as_secs());
    }
    // With 500 seeds over a 1800s window we expect a wide spread, certainly
    // far more than a handful of distinct values (proves it's not constant).
    assert!(
        seen.len() > 100,
        "expected a wide spread of offsets, got {} distinct",
        seen.len()
    );
}

#[test]
fn offset_spreads_across_slots_for_one_seed() {
    let mut seen = std::collections::BTreeSet::new();
    for slot in 0..500i64 {
        seen.insert(offset("fixed-uid", slot * 3600, MAX).as_secs());
    }
    assert!(
        seen.len() > 100,
        "adjacent slots must diverge, got {}",
        seen.len()
    );
}

#[test]
fn substitute_h_is_deterministic_and_in_range() {
    let a = substitute_h("H 2 * * *", "uid-1");
    let b = substitute_h("H 2 * * *", "uid-1");
    assert_eq!(a, b);
    // minute field resolved to a number 0-59; rest unchanged.
    let fields: Vec<&str> = a.split_whitespace().collect();
    let minute: u64 = fields[0].parse().expect("H resolved to a number");
    assert!(minute < 60);
    assert_eq!(&fields[1..], &["2", "*", "*", "*"]);
}

#[test]
fn substitute_h_different_seeds_differ() {
    let a = substitute_h("H 2 * * *", "uid-1");
    let b = substitute_h("H 2 * * *", "uid-2");
    assert_ne!(a, b, "different schedules should land in different minutes");
}

#[test]
fn substitute_h_multiple_h_diverge() {
    // Two H's in one expression must not collapse to the same number-space.
    let out = substitute_h("H H * * *", "uid-x");
    let fields: Vec<&str> = out.split_whitespace().collect();
    let minute: u64 = fields[0].parse().unwrap();
    let hour: u64 = fields[1].parse().unwrap();
    assert!(minute < 60);
    assert!(hour < 24);
}

#[test]
fn substitute_h_passes_through_non_h_and_malformed() {
    assert_eq!(substitute_h("0 2 * * *", "s"), "0 2 * * *");
    // Not 5 fields → returned unchanged (validate_cron handles shape).
    assert_eq!(substitute_h("0 2 * *", "s"), "0 2 * *");
}

#[test]
fn jitter_values_are_pinned_across_the_shared_hash() {
    // Captured from the pre-`naming::Fnv1a` inline implementation: HA replicas
    // and restarts rely on these never moving.
    assert_eq!(
        offset("schedule-uid", 1_700_000_000, MAX),
        Duration::from_secs(1440)
    );
    assert_eq!(substitute_h("H H H H H", "schedule-uid"), "5 16 15 5 2");
}
