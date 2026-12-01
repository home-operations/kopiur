use super::*;

// --- batch_fire_decision -------------------------------------------------

#[test]
fn batch_fire_decision_accumulates_when_empty() {
    let now = chrono::DateTime::from_timestamp(100, 0).unwrap();
    match batch_fire_decision(&[], now, Duration::from_secs(10), MAX_BATCH_MEMBERS) {
        BatchFire::Accumulate { retry_in } => assert_eq!(retry_in, Duration::from_secs(10)),
        other => panic!("expected Accumulate, got {other:?}"),
    }
}

#[test]
fn batch_fire_decision_fires_at_the_window_boundary() {
    let quiet = Duration::from_secs(10);
    let oldest = chrono::DateTime::from_timestamp(100, 0).unwrap();
    let members = vec![member("a", 100)];

    // Just under the window: accumulate with the exact remainder.
    let just_under = oldest + chrono::Duration::seconds(9);
    match batch_fire_decision(&members, just_under, quiet, MAX_BATCH_MEMBERS) {
        BatchFire::Accumulate { retry_in } => assert_eq!(retry_in, Duration::from_secs(1)),
        other => panic!("expected Accumulate, got {other:?}"),
    }

    // Exactly at the window: fires (`>=`).
    let at_window = oldest + chrono::Duration::seconds(10);
    match batch_fire_decision(&members, at_window, quiet, MAX_BATCH_MEMBERS) {
        BatchFire::Fire(fired) => assert_eq!(fired.len(), 1),
        other => panic!("expected Fire, got {other:?}"),
    }
}

#[test]
fn batch_fire_decision_max_override_fires_before_the_window() {
    let now = chrono::DateTime::from_timestamp(100, 0).unwrap();
    let members = vec![member("a", 100), member("b", 100), member("c", 100)];
    match batch_fire_decision(&members, now, Duration::from_secs(3600), 2) {
        BatchFire::Fire(fired) => assert_eq!(fired.len(), 2),
        other => panic!("expected Fire, got {other:?}"),
    }
}

#[test]
fn batch_fire_decision_fires_oldest_first_truncated() {
    let now = chrono::DateTime::from_timestamp(1000, 0).unwrap();
    let members = vec![
        member("newest", 900),
        member("oldest", 100),
        member("mid", 500),
    ];
    match batch_fire_decision(&members, now, Duration::from_secs(3600), 2) {
        BatchFire::Fire(fired) => {
            let names: Vec<&str> = fired.iter().map(|m| m.name.as_str()).collect();
            assert_eq!(names, vec!["oldest", "mid"]);
        }
        other => panic!("expected Fire, got {other:?}"),
    }
}

// --- batch byte budget (#477) ---------------------------------------------

fn long_path_member(uid: &str, secs: i64, path_len: usize) -> PendingMember {
    let mut m = member(uid, secs);
    m.anchor = SnapshotAnchor {
        source_path: format!("/{}", "p".repeat(path_len)),
        start_time: Some("2026-06-19T05:54:19Z".into()),
        username: Some("ns-name".into()),
        hostname: Some("cluster".into()),
    };
    m
}

fn items_bytes(members: &[PendingMember]) -> usize {
    members.iter().map(delete_item_bytes).sum()
}

/// A batch's serialized members must fit the work-spec env var (the Job
/// builder refuses over `MAX_WORK_SPEC_BYTES`). Long source paths made even
/// the old 200-member cap too big, a Job that could never be built.
#[test]
fn a_fired_batch_fits_the_work_spec_byte_budget() {
    let fireable: Vec<_> = (0..MAX_BATCH_MEMBERS as i64)
        .map(|i| long_path_member(&format!("u{i:05}"), i, 1000))
        .collect();
    let BatchFire::Fire(fired) = batch_fire_decision(
        &fireable,
        chrono::Utc::now(),
        BATCH_QUIET_WINDOW,
        MAX_BATCH_MEMBERS,
    ) else {
        panic!("a full batch fires");
    };
    assert!(!fired.is_empty());
    assert!(
        fired.len() < fireable.len(),
        "the byte budget must bind here"
    );
    assert!(items_bytes(&fired) <= BATCH_ITEMS_BYTE_BUDGET);
    // Oldest first, and the same prefix whatever the input order, so the
    // deterministic Job name (409 dedup) cannot flap between reconciles.
    let mut reversed = fireable.clone();
    reversed.reverse();
    let BatchFire::Fire(again) = batch_fire_decision(
        &reversed,
        chrono::Utc::now(),
        BATCH_QUIET_WINDOW,
        MAX_BATCH_MEMBERS,
    ) else {
        panic!("fires");
    };
    assert_eq!(fired, again);
    assert_eq!(fired[0].uid, "u00000");
}

#[test]
fn a_single_oversized_member_still_fires_alone() {
    let fireable = vec![
        long_path_member("big", 1, BATCH_ITEMS_BYTE_BUDGET),
        member("small", 2),
    ];
    let BatchFire::Fire(fired) =
        batch_fire_decision(&fireable, chrono::Utc::now(), BATCH_QUIET_WINDOW, 10)
    else {
        panic!("fires");
    };
    assert_eq!(fired.len(), 1, "never an empty wave");
    assert_eq!(fired[0].uid, "big");
}

// --- batch_job_limits ------------------------------------------------------

/// #477: with delete batches single-flight per repository, one wedged Job
/// blocks every later wave for that repository until it ends. The blanket
/// 48h mover deadline would make that two days, so batch Jobs carry their
/// own short one. A bulk delete finishes in seconds.
#[test]
fn batch_jobs_carry_a_short_deadline_and_no_ttl() {
    let limits = batch_job_limits();
    assert_eq!(
        limits.active_deadline_seconds,
        Some(BATCH_DELETE_DEADLINE_SECONDS)
    );
    assert_eq!(
        limits.ttl_seconds_after_finished, None,
        "reaping is explicit"
    );
}
