use super::*;

/// **The IMPORTANT-1 regression, through the real reconcile.** A schedule that
/// sets `spec.schedule.jitter` but no `timezone` on its FIRST reconcile, while
/// its repository is unreadable (the routine GitOps bundle-apply ordering). The
/// self-heal pin must still carry the window the user explicitly asked for —
/// pinning it un-jittered would be permanent for that pin, because
/// `pin_needs_recompute` never revisits an absent recorded window.
#[tokio::test]
async fn a_degraded_first_pin_records_the_schedules_own_jitter() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = body_recording_client(log.clone(), |_method, path| {
        if path.contains("/snapshotpolicies/") {
            return (StatusCode::OK, policy_body("apps", "pg"));
        }
        if path.contains("/repositories/") {
            // The referent is not there yet (or not readable yet).
            return (StatusCode::INTERNAL_SERVER_ERROR, ok_status());
        }
        if path.contains("/snapshotschedules/") {
            return (StatusCode::OK, schedule_body("apps", "nightly"));
        }
        (StatusCode::OK, ok_status())
    });
    let ctx = Context::test_context(client);
    prime_snapshot_store(&ctx, vec![], true);

    // No status at all (first reconcile), own jitter, inherited timezone.
    let mut schedule = schedule_fixture("apps", "nightly", ConcurrencyPolicy::Forbid);
    schedule.spec.schedule.jitter = Some("10m".into());
    reconcile_inner(&schedule, &ctx)
        .await
        .expect("a degraded first pin must not fail the reconcile");

    let requests = log.lock().unwrap().clone();
    let pin = requests
        .iter()
        .find(|(line, _)| line.contains("/snapshotschedules/nightly/status"))
        .and_then(|(_, body)| body.pointer("/status/nextSchedule").cloned())
        .expect("a first reconcile must pin nextSchedule");
    assert_eq!(
        pin["jitter"], "10m",
        "the own window needed no lookup — a degraded pass must still pin it, or \
             this schedule fires un-jittered forever"
    );
    assert_eq!(
        pin["timezone"], "UTC",
        "the INHERITED half is the one that self-heals"
    );
}

/// A `SnapshotSchedule` with `nextSchedule` already pinned to a PAST slot in
/// a fixed zone, so `reconcile_inner` enters the pinned-slot branch with
/// `disposition == Fire`.
///
/// It sets an explicit `schedule.timezone` but no `schedule.jitter`, so
/// `resolve_effective_schedule` still consults the target policy's repository
/// for the jitter half — and, against these fixtures' scripted clients (which
/// answer `/repositories/` with a bare `Status`), that read fails and the pass
/// is `Degraded`. That is deliberately harmless here and is exactly the
/// invariant under test elsewhere: `Degraded` keeps the pin's own recorded
/// timezone (UTC) and window (none) in effect, so the fire path below behaves
/// identically to a clean resolution.
fn pinned_schedule(ns: &str, name: &str, slot: DateTime<Utc>) -> SnapshotSchedule {
    let mut s = schedule_fixture(ns, name, ConcurrencyPolicy::Replace);
    s.spec.schedule.timezone = Some("UTC".into());
    s.metadata.generation = Some(3);
    s.status = Some(kopiur_api::SnapshotScheduleStatus {
        next_schedule: Some(kopiur_api::snapshot_schedule::ScheduleRef {
            cron: None,
            at: Some(slot.to_rfc3339()),
            timezone: Some("UTC".into()),
            jitter: None,
            snapshot_ref: None,
        }),
        ..Default::default()
    });
    s
}

/// **The deliverable-4 wiring test, and the CRITICAL-1 regression guard.**
///
/// Drives the real `reconcile_inner` for a `Replace` schedule whose pinned
/// slot is due and which has one `Running` child from a PREVIOUS slot. It
/// asserts the whole wired path in one pass: the old run's mover Job is
/// deleted, its CR is stamped `pruned-by: replaced-run` and deleted, a
/// `ReplacedActiveRun` event is published, and the new slot's child is minted
/// — all before the schedule's status patch.
///
/// The second half is the regression: the freshly-minted child is fed back in
/// and the SAME reconcile is retried (the crashed-before-status-patch shape).
/// The retry must cancel NOTHING — pre-fix it would delete its own output and
/// the slot would be recorded as fired with no backup behind it.
#[tokio::test]
async fn reconcile_replace_cancels_the_prior_run_mints_the_new_one_and_never_eats_its_own() {
    let slot = at(2026, 8, 4, 3, 0);
    let ns = "apps";
    let new_child = scheduled_backup_name("nightly", slot);

    // One request log per pass, plus a switchable children population.
    let run_pass = |children: Vec<Snapshot>| async move {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let client = scripted_client(log.clone(), move |method, path| {
            if path.contains("/snapshotpolicies/") {
                return (StatusCode::OK, policy_body("apps", "pg"));
            }
            if path.contains("/snapshotschedules/") {
                return (
                    StatusCode::OK,
                    serde_json::json!({
                        "apiVersion": crate::consts::API_VERSION,
                        "kind": "SnapshotSchedule",
                        "metadata": { "name": "nightly", "namespace": "apps", "uid": "uid-nightly" },
                        "spec": { "schedule": { "cron": "0 3 * * *" }, "policyRef": { "name": "pg" } },
                    }),
                );
            }
            if method != http::Method::DELETE && path.contains("/snapshots/") {
                return (StatusCode::OK, live_snapshot_body("apps", "prior-run"));
            }
            (StatusCode::OK, ok_status())
        });
        let ctx = Context::test_context(client);
        // A synced store serves the children AND `slot_twin` (so the new
        // child's absence is read from the cache, no extra GET).
        prime_snapshot_store(&ctx, children, true);
        let schedule = pinned_schedule("apps", "nightly", slot);
        let action = reconcile_inner(&schedule, &ctx).await;
        let requests = log.lock().unwrap().clone();
        (action, requests)
    };

    // --- Pass 1: a PRIOR slot's Running child is replaced -----------------
    let mut prior = created_at(
        "prior-run",
        Some(SnapshotPhase::Running),
        slot - chrono::Duration::hours(24),
    );
    prior.metadata.namespace = Some(ns.into());
    prior.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    prior.spec.on_schedule_delete = Some(ScheduleDeletePolicy::Retain);

    let (action, requests) = run_pass(vec![prior.clone()]).await;
    assert!(action.is_ok(), "reconcile failed: {action:?}");

    let joined = requests.join("\n");
    assert!(
        requests
            .iter()
            .any(|r| r.starts_with("DELETE ") && r.contains("/jobs/prior-run")),
        "the prior run's mover Job must be deleted:\n{joined}"
    );
    let stamp = requests
        .iter()
        .position(|r| r.starts_with("PATCH ") && r.contains("/snapshots/prior-run"))
        .expect("the prior run must be stamped pruned-by");
    let cr_delete = requests
        .iter()
        .position(|r| r.starts_with("DELETE ") && r.contains("/snapshots/prior-run"))
        .expect("the prior run's CR must be deleted");
    assert!(stamp < cr_delete, "stamp before delete:\n{joined}");
    assert!(
        requests.iter().any(|r| r.contains("/events")),
        "a ReplacedActiveRun event must be published:\n{joined}"
    );
    // The new slot's child is minted in the SAME pass...
    let mint = requests
        .iter()
        .position(|r| r.starts_with("PATCH ") && r.contains(&format!("/snapshots/{new_child}")))
        .unwrap_or_else(|| panic!("the new slot child must be minted:\n{joined}"));
    // ...after the cancellation, and before the schedule's status patch.
    assert!(cr_delete < mint, "cancel before mint:\n{joined}");
    let status = requests
        .iter()
        .position(|r| r.contains("/snapshotschedules/nightly/status"))
        .expect("the schedule status must be patched");
    assert!(mint < status, "mint before the status patch:\n{joined}");

    // --- Pass 2: the RETRY, with this slot's own child present ------------
    // Exactly the crashed-before-the-status-patch state: the pin is still on
    // `slot`, so the retry re-enters at `Fire` and sees its own minted child.
    let mut own = created_at(&new_child, Some(SnapshotPhase::Pending), slot);
    own.metadata.namespace = Some(ns.into());
    own.metadata.labels = Some(BTreeMap::from([(
        crate::consts::SCHEDULE_LABEL.to_string(),
        "nightly".to_string(),
    )]));
    own.spec.on_schedule_delete = Some(ScheduleDeletePolicy::Retain);

    let (action, requests) = run_pass(vec![own]).await;
    assert!(action.is_ok(), "retry reconcile failed: {action:?}");
    let joined = requests.join("\n");
    assert!(
        !requests.iter().any(|r| r.starts_with("DELETE ")),
        "a retry must cancel NOTHING — it would be deleting its own just-minted \
             child, and the slot would be recorded as fired with no backup:\n{joined}"
    );
    assert!(
        !requests.iter().any(|r| r.contains("/events")),
        "no run was replaced, so no ReplacedActiveRun event:\n{joined}"
    );
    assert!(
        requests
            .iter()
            .any(|r| r.starts_with("PATCH ") && r.contains(&format!("/snapshots/{new_child}"))),
        "the retry re-applies the same child idempotently:\n{joined}"
    );
}

/// The plan drives the disposition, and only for `Replace`: `Forbid` and
/// `Allow` must be byte-identical to their pre-M4 behavior (no plan is even
/// computed for them, so no victim can ever be selected).
#[test]
fn only_replace_computes_a_plan_and_forbid_allow_are_unchanged() {
    let slot = at(2026, 8, 4, 3, 0);
    let due = at(2026, 8, 4, 3, 5);
    let in_flight = [run_in_phase("run", Some(SnapshotPhase::Running), false)];
    let runs = classify_active_runs(&in_flight);
    assert!(runs.active);

    // Forbid: an active run still simply waits — the pinned slot is the
    // single catch-up, no deletes, exactly as before.
    assert_eq!(
        slot_disposition(
            &schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Forbid, None),
            slot,
            due,
            runs.active
        ),
        SlotDisposition::Wait
    );
    // Allow: the declared-overlap contract — fires alongside, no deletes.
    assert_eq!(
        slot_disposition(
            &schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Allow, None),
            slot,
            due,
            runs.active
        ),
        SlotDisposition::Fire
    );
    // Replace: also Fire from `slot_disposition`'s point of view (that is
    // what `concurrency_allows` returning true means) — the replacement is
    // then what `replace_plan` decides on the SAME children.
    assert_eq!(
        slot_disposition(
            &schedule_spec("0 3 * * *", false, ConcurrencyPolicy::Replace, None),
            slot,
            due,
            runs.active
        ),
        SlotDisposition::Fire
    );
    assert_eq!(
        replace_plan(&in_flight, replace_slot()),
        ReplacePlan::Delete(vec!["run".into()])
    );
}

/// The wiring invariant the reconciler leans on: when `replace_plan` says
/// `BlockedUnreadable`, `classify_active_runs` must independently produce
/// the SAME `UnreadableRun`. The Fire→Wait downgrade re-uses
/// `runs.unreadable` (not the plan's copy) to feed the `ScheduleRunnable`
/// gate, so if the two ever picked different children — or one found a
/// blocker the other didn't — `Replace` would downgrade to Wait with an
/// EMPTY blocker and hang at the 1s requeue floor with nothing explaining why.
#[test]
fn replace_and_classify_agree_on_the_unreadable_blocker() {
    let children = [
        run_in_phase("finished", Some(SnapshotPhase::Succeeded), false),
        run_in_phase("also-running", Some(SnapshotPhase::Running), false),
        run_in_phase(
            "skewed-a",
            Some(SnapshotPhase::Unknown("Quiescing".into())),
            false,
        ),
        run_in_phase(
            "skewed-b",
            Some(SnapshotPhase::Unknown("Draining".into())),
            false,
        ),
    ];
    let runs = classify_active_runs(&children);
    let blocker = runs.unreadable.expect("the gate must name a blocker");
    assert_eq!(
        replace_plan(&children, replace_slot()),
        ReplacePlan::BlockedUnreadable(blocker.clone()),
        "both kernels must name the FIRST unreadable child"
    );
    assert_eq!(blocker.snapshot, "skewed-a");

    // And the converse: no unreadable child ⇒ neither reports one, so the
    // downgrade never fires and the plan is free to delete.
    let readable = [run_in_phase("run", Some(SnapshotPhase::Running), false)];
    assert_eq!(classify_active_runs(&readable).unreadable, None);
    assert!(matches!(
        replace_plan(&readable, replace_slot()),
        ReplacePlan::Delete(_)
    ));
}
