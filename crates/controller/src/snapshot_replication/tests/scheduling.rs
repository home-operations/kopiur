use super::*;
use crate::replication_run::{cap, due_slot, next_wakeup, slot_for};
use crate::snapshot_schedule::SLOT_REQUEUE_CAP as REQUEUE_CAP;

/// The skew seam: only a phase this build cannot decode is named, and the
/// ordinary states (no status, no phase, a known phase) stay quiet — a
/// warning on every pass of a healthy replication would be noise nobody
/// reads, which is how a real skew gets missed.
#[test]
fn only_an_undecodable_phase_is_named_as_skew() {
    let none_at_all = srepl_with("0 6 * * *", None);
    assert_eq!(unreadable_phase(&none_at_all), None, "no status yet");

    let no_phase = srepl_with("0 6 * * *", Some(SnapshotReplicationStatus::default()));
    assert_eq!(unreadable_phase(&no_phase), None, "status without a phase");

    for known in [
        SnapshotReplicationPhase::Pending,
        SnapshotReplicationPhase::Replicating,
        SnapshotReplicationPhase::Succeeded,
        SnapshotReplicationPhase::Failed,
        SnapshotReplicationPhase::Suspended,
    ] {
        let r = srepl_with(
            "0 6 * * *",
            Some(SnapshotReplicationStatus {
                phase: Some(known.clone()),
                ..Default::default()
            }),
        );
        assert_eq!(unreadable_phase(&r), None, "{known:?} is readable");
    }

    // What a NEWER operator wrote: decoded verbatim into `Unknown`, and
    // reported with the raw string so the log names the actual value.
    let skewed = srepl_with(
        "0 6 * * *",
        Some(SnapshotReplicationStatus {
            phase: Some(SnapshotReplicationPhase::Unknown("Verifying".into())),
            ..Default::default()
        }),
    );
    assert_eq!(unreadable_phase(&skewed), Some("Verifying"));
}

// --- scheduling kernel -----------------------------------------------

#[test]
fn first_ever_reconcile_is_due() {
    let r = srepl_with("0 6 * * *", None);
    assert!(due_slot(&r, Utc::now(), None).is_some());
}

// A fixed mid-slot instant (Saturday 12:02:33 UTC) for tests that anchor a
// last-run time relative to "now". With a live Utc::now(), a run landing in
// the first second after a cron boundary (e.g. 05:15:00 for `*/5 * * * *`)
// puts a genuinely new slot between the `now - 1s` anchor and now, and the
// kernel rightly fires — a ~1/300 CI flake, not an operator bug. Same
// pinning as `maintenance::tests::pinned_now`.
fn pinned_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-06T12:02:33Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn not_due_right_after_a_run() {
    let now = pinned_now();
    let just = (now - chrono::Duration::seconds(1)).to_rfc3339();
    let status = SnapshotReplicationStatus {
        last_replicated: Some(just),
        ..Default::default()
    };
    let r = srepl_with("0 6 * * *", Some(status));
    assert!(
        due_slot(&r, now, None).is_none(),
        "a replication that just ran must not be immediately due again"
    );
}

#[test]
fn requeue_is_capped() {
    let now = Utc::now();
    let just = (now - chrono::Duration::seconds(1)).to_rfc3339();
    let status = SnapshotReplicationStatus {
        last_replicated: Some(just),
        ..Default::default()
    };
    let r = srepl_with("0 6 * * *", Some(status));
    assert!(cap(next_wakeup(&r, now, None, None)) <= REQUEUE_CAP);
}

#[test]
fn due_slot_honors_source_repo_schedule_default_timezone() {
    // No own timezone on the schedule, so the SOURCE repository's default
    // must be what shifts the evaluated slot (tz precedence: spec → source
    // repo scheduleDefaults → UTC).
    let now = DateTime::parse_from_rfc3339("2026-06-09T06:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let just = (now - chrono::Duration::hours(2)).to_rfc3339();
    let status = SnapshotReplicationStatus {
        last_replicated: Some(just),
        ..Default::default()
    };
    let r = srepl_with("0 6 * * *", Some(status));
    assert!(
        due_slot(&r, now, None).is_some(),
        "UTC (no repo default) → 06:00 UTC has already passed"
    );
    assert!(
        due_slot(&r, now, Some(&tz_defaults("America/Los_Angeles"))).is_none(),
        "the source repo's scheduleDefaults.timezone must shift the evaluated slot"
    );
}

// --- scheduleDefaults.jitter cascade --------------------------------------
// `spec.schedule.jitter` -> source repo `scheduleDefaults.jitter` -> none.
// Asserted by comparing slots (the offset is `fnv1a(seed, slot)`-derived, so
// "the window was applied" is proven by matching an explicit own value and
// differing from the un-jittered slot) — seed-independent, so it cannot rot.

/// The `after` anchor the jitter tests below share.
fn jitter_after() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-06-09T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn slot_for_inherits_the_source_repo_default_jitter() {
    let after = jitter_after();
    let r = srepl_with("0 5 * * *", None);
    let bare = slot_for(&r, after, None).unwrap();
    let inherited = slot_for(&r, after, Some(&jitter_defaults("1h"))).unwrap();
    assert_ne!(
        inherited, bare,
        "an inherited window must actually spread the slot"
    );
    let mut own = srepl_with("0 5 * * *", None);
    own.spec.schedule.jitter = Some("1h".into());
    assert_eq!(
        inherited,
        slot_for(&own, after, None).unwrap(),
        "inheritance must resolve to the same window as setting it directly"
    );
}

#[test]
fn slot_for_own_jitter_wins_over_the_repo_default() {
    let after = jitter_after();
    let mut r = srepl_with("0 5 * * *", None);
    r.spec.schedule.jitter = Some("1h".into());
    assert_eq!(
        slot_for(&r, after, Some(&jitter_defaults("10m"))).unwrap(),
        slot_for(&r, after, None).unwrap(),
        "an own `spec.schedule.jitter` must ignore the repo default entirely"
    );
}

#[test]
fn slot_for_with_neither_jitter_is_the_bare_cron_slot() {
    let after = jitter_after();
    let r = srepl_with("0 5 * * *", None);
    let slot = slot_for(&r, after, None).unwrap();
    assert_eq!(slot.to_rfc3339(), "2026-06-09T05:00:00+00:00");
    // Byte-identical regression: a timezone-only repo default is the
    // pre-jitter world and must not move the slot.
    assert_eq!(
        slot_for(&r, after, Some(&tz_defaults("UTC"))).unwrap(),
        slot
    );
}

#[test]
fn job_name_deterministic_and_bounded() {
    let slot = DateTime::parse_from_rfc3339("2026-06-09T06:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let n = snapshot_replication_job_name("offsite", slot);
    assert!(n.len() <= 52);
    assert!(n.starts_with("offsite-srepl-"));
    assert_eq!(n, snapshot_replication_job_name("offsite", slot));
    let long = "a-very-long-snapshot-replication-name-blowing-the-dns-budget";
    assert!(snapshot_replication_job_name(long, slot).len() <= 52);
}
