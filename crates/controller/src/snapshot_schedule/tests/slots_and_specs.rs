use super::*;

/// #547: the admission warning's `<schedule>-<slot>` arithmetic must match
/// the name this controller actually mints, or it would warn at the wrong length.
#[test]
fn the_schedule_name_warning_matches_the_minted_snapshot_name_length() {
    let slot = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    for len in [42, 43] {
        let schedule = "s".repeat(len);
        let minted = scheduled_backup_name(&schedule, slot);
        let warns = kopiur_api::validate::scheduled_job_name_length_warning(&schedule).is_some();
        assert_eq!(
            warns,
            minted.len() > kopiur_api::consts::JOB_NAME_MAX,
            "{minted} ({} chars)",
            minted.len()
        );
    }
}

#[test]
fn slot_disposition_truth_table() {
    use ConcurrencyPolicy::{Allow, Forbid};
    let spec = |suspend, policy, deadline| schedule_spec("0 3 * * *", suspend, policy, deadline);
    let slot = at(2026, 8, 4, 3, 0);
    let before = at(2026, 8, 4, 2, 59);
    let soon_after = at(2026, 8, 4, 3, 5); // 300s past the slot
    let long_after = at(2026, 8, 4, 4, 0); // 3600s past the slot

    // Not yet due → Wait.
    assert_eq!(
        slot_disposition(&spec(false, Forbid, None), slot, before, false),
        SlotDisposition::Wait
    );
    // Due, no deadline → Fire (this is also the fire-once-on-recovery path:
    // a stale pin from an outage window fires exactly once).
    assert_eq!(
        slot_disposition(&spec(false, Forbid, None), slot, long_after, false),
        SlotDisposition::Fire
    );
    // Suspended → Wait, even when due (and even when expired: the pin is
    // frozen while suspended; unsuspending an expired slot skips it below).
    assert_eq!(
        slot_disposition(&spec(true, Forbid, Some(600)), slot, long_after, false),
        SlotDisposition::Wait
    );
    // Forbid + active run → Wait: the pinned slot is the single catch-up.
    assert_eq!(
        slot_disposition(&spec(false, Forbid, None), slot, soon_after, true),
        SlotDisposition::Wait
    );
    // Allow + active run → Fire (declared overlap contract).
    assert_eq!(
        slot_disposition(&spec(false, Allow, None), slot, soon_after, true),
        SlotDisposition::Fire
    );
    // Within the deadline → still fires.
    assert_eq!(
        slot_disposition(&spec(false, Forbid, Some(600)), slot, soon_after, false),
        SlotDisposition::Fire
    );
    // Expired past the deadline → SkipExpired (the #345 M1 regression: the
    // old boolean collapsed this into "don't fire", and the caller then
    // waited on a PAST slot at a 1s requeue floor forever).
    assert_eq!(
        slot_disposition(&spec(false, Forbid, Some(600)), slot, long_after, false),
        SlotDisposition::SkipExpired
    );
    // Deadline expiry wins over Forbid+active: a slot a long run pushed past
    // its deadline is skipped, not queued behind the run.
    assert_eq!(
        slot_disposition(&spec(false, Forbid, Some(600)), slot, long_after, true),
        SlotDisposition::SkipExpired
    );
    // The boolean view never fires an expired slot.
    assert!(!should_create_backup(
        &spec(false, Forbid, Some(600)),
        slot,
        long_after,
        false
    ));
}

#[test]
fn scheduled_backup_spec_inherits_default_deletion_policy() {
    // Issue #238: the recipe's defaultDeletionPolicy must be stamped onto the
    // produced Snapshot, so a policy asking for Retain isn't silently
    // overridden to Delete by the webhook's origin-aware default.
    let pref = PolicyRef {
        name: "test-pvc".into(),
        namespace: None,
    };
    let retain = scheduled_backup_spec(
        &pref,
        Some(DeletionPolicy::Retain),
        ScheduleDeletePolicy::Retain,
        None,
        None,
    );
    assert_eq!(retain.deletion_policy, Some(DeletionPolicy::Retain));
    assert_eq!(
        retain.policy_ref.as_ref().map(|r| r.name.as_str()),
        Some("test-pvc")
    );

    let orphan = scheduled_backup_spec(
        &pref,
        Some(DeletionPolicy::Orphan),
        ScheduleDeletePolicy::Retain,
        None,
        None,
    );
    assert_eq!(orphan.deletion_policy, Some(DeletionPolicy::Orphan));

    // An unset recipe default leaves the field None, so the webhook's
    // safe origin-aware Delete default still applies (no behavior change).
    let unset = scheduled_backup_spec(&pref, None, ScheduleDeletePolicy::Retain, None, None);
    assert_eq!(unset.deletion_policy, None);
}

#[test]
fn scheduled_backup_spec_stamps_on_schedule_delete() {
    let pref = PolicyRef {
        name: "pg".into(),
        namespace: None,
    };
    // The cascade policy is stamped EXPLICITLY (never left None) so the
    // finalizer's cascade guard reads a concrete value — both defaults.
    let retain = scheduled_backup_spec(&pref, None, ScheduleDeletePolicy::Retain, None, None);
    assert_eq!(
        retain.on_schedule_delete,
        Some(ScheduleDeletePolicy::Retain)
    );
    let delete = scheduled_backup_spec(&pref, None, ScheduleDeletePolicy::Delete, None, None);
    assert_eq!(
        delete.on_schedule_delete,
        Some(ScheduleDeletePolicy::Delete)
    );
    // The existing deletionPolicy threading is unchanged by the new param.
    let threaded = scheduled_backup_spec(
        &pref,
        Some(DeletionPolicy::Orphan),
        ScheduleDeletePolicy::Delete,
        None,
        None,
    );
    assert_eq!(threaded.deletion_policy, Some(DeletionPolicy::Orphan));
    assert_eq!(
        threaded.on_schedule_delete,
        Some(ScheduleDeletePolicy::Delete)
    );
}

#[test]
fn children_needing_cascade_stamp_selects_only_the_drifted_live_children() {
    let children = vec![
        child("differs", Some(ScheduleDeletePolicy::Retain), false), // Retain vs Delete → select
        child("matches", Some(ScheduleDeletePolicy::Delete), false), // already Delete → skip
        child("absent", None, false),                                // absent vs Delete → select
        child("terminating", Some(ScheduleDeletePolicy::Retain), true), // drifted but terminating → skip
    ];
    let selected = children_needing_cascade_stamp(&children, ScheduleDeletePolicy::Delete);
    assert_eq!(selected, vec!["differs".to_string(), "absent".to_string()]);
}

#[test]
fn children_needing_cascade_stamp_skips_absent_when_desired_is_retain() {
    // Absent already resolves to Retain — stamping it would be pure churn.
    let children = vec![
        child("absent", None, false),
        child("already-retain", Some(ScheduleDeletePolicy::Retain), false),
        child("drifted-delete", Some(ScheduleDeletePolicy::Delete), false), // Delete vs Retain → select
    ];
    let selected = children_needing_cascade_stamp(&children, ScheduleDeletePolicy::Retain);
    assert_eq!(selected, vec!["drifted-delete".to_string()]);
}

#[test]
fn slot_fire_blocked_only_by_a_terminating_slot_twin() {
    // No existing slot CR → fire.
    assert!(!slot_fire_blocked_by_terminating(None));
    // A live slot twin → fire (the server-side apply idempotently converges).
    let live = child("slot", Some(ScheduleDeletePolicy::Retain), false);
    assert!(!slot_fire_blocked_by_terminating(Some(&live)));
    // A terminating slot twin → SKIP (never fire-into-a-terminating-object).
    let terminating = child("slot", Some(ScheduleDeletePolicy::Retain), true);
    assert!(slot_fire_blocked_by_terminating(Some(&terminating)));
}

#[test]
fn parse_go_duration_handles_units() {
    assert_eq!(parse_go_duration("30m"), Some(StdDuration::from_secs(1800)));
    assert_eq!(parse_go_duration("1h"), Some(StdDuration::from_secs(3600)));
    assert_eq!(parse_go_duration("45s"), Some(StdDuration::from_secs(45)));
    assert_eq!(parse_go_duration("120"), Some(StdDuration::from_secs(120)));
    assert_eq!(parse_go_duration(""), None);
    assert_eq!(parse_go_duration("bogus"), None);
}

/// The fan-out cap guard (#368): the boundary arithmetic and the
/// Stalled-style `FanoutCapped` condition wiring.
#[test]
fn fanout_cap_guard_and_condition() {
    // Boundary: exactly the cap is allowed; one past it is not.
    assert!(!fanout_cap_exceeded(400, 1));
    assert!(!fanout_cap_exceeded(50, 8));
    assert!(fanout_cap_exceeded(401, 1));
    assert!(fanout_cap_exceeded(51, 8));
    assert!(!fanout_cap_exceeded(0, 8));
    // Overflow-safe.
    assert!(fanout_cap_exceeded(usize::MAX, 2));

    let sched: SnapshotSchedule = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": "nightly", "namespace": "apps", "generation": 3 },
        "spec": { "schedule": { "cron": "0 3 * * *" }, "policyRef": { "name": "pg" } }
    }))
    .expect("schedule fixture");
    let skips = vec![FanoutCapSkip {
        policy: "pg".into(),
        members: 60,
        repos: 8,
    }];
    let (conds, _) = schedule_ready_status(
        &sched,
        None,
        None,
        Some(&skips),
        &no_runs(),
        Default::default(),
    );
    let conds: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(conds).expect("conditions decode");
    let capped = conds
        .iter()
        .find(|c| c.type_ == crate::consts::SCHEDULE_FANOUT_CAPPED_CONDITION)
        .expect("FanoutCapped present");
    assert_eq!(capped.status, "True");
    assert_eq!(capped.reason, crate::consts::FANOUT_TOO_LARGE_REASON);
    assert!(capped.message.contains("pg"), "{}", capped.message);
    assert!(capped.message.contains("480"), "{}", capped.message);

    // A clean fire (Some(&[])) self-clears it…
    let (conds, _) = schedule_ready_status(
        &sched,
        None,
        None,
        Some(&[]),
        &no_runs(),
        Default::default(),
    );
    let conds: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(conds).expect("conditions decode");
    let capped = conds
        .iter()
        .find(|c| c.type_ == crate::consts::SCHEDULE_FANOUT_CAPPED_CONDITION)
        .expect("FanoutCapped present");
    assert_eq!(capped.status, "False");
    // …while a wait/hold pass (None) asserts nothing about it.
    let (conds, _) =
        schedule_ready_status(&sched, None, None, None, &no_runs(), Default::default());
    let conds: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> =
        serde_json::from_value(conds).expect("conditions decode");
    assert!(
        !conds
            .iter()
            .any(|c| c.type_ == crate::consts::SCHEDULE_FANOUT_CAPPED_CONDITION)
    );
}

/// Golden: a single-repo scheduled child's spec is byte-identical to the
/// pre-multi-repo wire (NO `repository` key), and a multi-repo cell's pin
/// lands verbatim.
#[test]
fn scheduled_backup_spec_repository_pin_wire_golden() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    let pref = PolicyRef {
        name: "pg".into(),
        namespace: None,
    };
    let single = scheduled_backup_spec(&pref, None, ScheduleDeletePolicy::Retain, None, None);
    let wire = serde_json::to_value(&single).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({
            "policyRef": { "name": "pg" },
            "onScheduleDelete": "Retain",
        }),
        "single-repo scheduled spec must stay byte-identical (no repository key)"
    );

    let pinned = scheduled_backup_spec(
        &pref,
        None,
        ScheduleDeletePolicy::Retain,
        None,
        Some(RepositoryRef {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            namespace: Some("apps".into()),
        }),
    );
    let wire = serde_json::to_value(&pinned).unwrap();
    assert_eq!(
        wire["repository"],
        serde_json::json!({ "kind": "Repository", "name": "nas", "namespace": "apps" })
    );
}

// --- cron_spec_slot / sleep_until_slot (shared per-CronSpec slot math) ----

fn cron(cron: &str, timezone: Option<&str>, jitter: Option<&str>) -> kopiur_api::common::CronSpec {
    kopiur_api::common::CronSpec {
        cron: cron.into(),
        timezone: timezone.map(Into::into),
        jitter: jitter.map(Into::into),
    }
}

#[test]
fn cron_spec_slot_tz_cascade() {
    let after = Utc.with_ymd_and_hms(2026, 6, 8, 12, 0, 0).unwrap();
    let repo_ny = ScheduleDefaults {
        timezone: Some("America/New_York".into()),
        jitter: None,
    };
    let slot = |spec: &kopiur_api::common::CronSpec, shared: Option<&str>, d| {
        cron_spec_slot("uid", spec, shared, after, d)
            .unwrap()
            .to_rfc3339()
    };
    // Own tz beats the shared tz and the repo default (02:00 Tokyo = 17:00Z).
    let own = cron("0 2 * * *", Some("Asia/Tokyo"), None);
    assert_eq!(
        slot(&own, Some("Europe/Berlin"), Some(&repo_ny)),
        "2026-06-08T17:00:00+00:00"
    );
    // Shared tz beats the repo default — the old maintenance 3-level cascade,
    // byte-for-byte (02:00 CEST = 00:00Z).
    let bare = cron("0 2 * * *", None, None);
    assert_eq!(
        slot(&bare, Some("Europe/Berlin"), Some(&repo_ny)),
        "2026-06-09T00:00:00+00:00"
    );
    // Repo default beats UTC (02:00 EDT = 06:00Z) ...
    assert_eq!(
        slot(&bare, None, Some(&repo_ny)),
        "2026-06-09T06:00:00+00:00"
    );
    // ... and UTC is the last resort.
    assert_eq!(slot(&bare, None, None), "2026-06-09T02:00:00+00:00");
    // Own jitter beats the repo jitter (identical to setting it with no default).
    let own_jitter = cron("0 2 * * *", None, Some("1h"));
    assert_eq!(
        cron_spec_slot(
            "uid",
            &own_jitter,
            None,
            after,
            Some(&jitter_defaults("10m"))
        )
        .unwrap(),
        cron_spec_slot("uid", &own_jitter, None, after, None).unwrap(),
    );
    // A repo jitter fills a genuinely absent own jitter.
    assert_eq!(
        cron_spec_slot("uid", &bare, None, after, Some(&jitter_defaults("1h"))).unwrap(),
        cron_spec_slot("uid", &own_jitter, None, after, None).unwrap(),
    );
}

#[test]
fn sleep_until_slot_clamps_to_floor_and_cap() {
    let now = Utc.with_ymd_and_hms(2026, 6, 8, 12, 0, 0).unwrap();
    let (floor, cap) = (StdDuration::from_secs(30), StdDuration::from_secs(1800));
    let at = |secs: i64| Some(now + chrono::Duration::seconds(secs));
    assert_eq!(
        sleep_until_slot(at(600), now, floor, cap),
        StdDuration::from_secs(600)
    );
    assert_eq!(sleep_until_slot(at(5), now, floor, cap), floor, "floored");
    assert_eq!(sleep_until_slot(at(7200), now, floor, cap), cap, "capped");
    assert_eq!(sleep_until_slot(at(0), now, floor, cap), floor, "due now");
    assert_eq!(
        sleep_until_slot(at(-60), now, floor, cap),
        floor,
        "past due"
    );
    assert_eq!(sleep_until_slot(None, now, floor, cap), floor, "no slot");
}
