use super::*;

#[test]
fn child_meta_omits_empty_labels() {
    let m = child_meta("n", "ns", BTreeMap::new(), None);
    assert_eq!(m.name.as_deref(), Some("n"));
    assert!(m.labels.is_none());
}

// --- child_labels always carries managed-by (§14(c)) --------------------

#[test]
fn child_labels_always_includes_managed_by() {
    // Empty extra → still has managed-by=kopiur.
    let l = child_labels(&[]);
    assert_eq!(
        l.get(crate::consts::MANAGED_BY_LABEL).map(String::as_str),
        Some("kopiur")
    );
    // Extra labels are merged in alongside managed-by.
    let l2 = child_labels(&[("kopiur.home-operations.com/config", "pg")]);
    assert_eq!(
        l2.get(crate::consts::MANAGED_BY_LABEL).map(String::as_str),
        Some("kopiur")
    );
    assert_eq!(
        l2.get("kopiur.home-operations.com/config")
            .map(String::as_str),
        Some("pg")
    );
}

// --- set_ready kstatus conditions (§2) ----------------------------------

#[test]
fn set_ready_emits_ready_reconciling_stalled_per_outcome() {
    // Ready → Ready=True, Reconciling=False, Stalled=False, with observedGeneration.
    let out = set_ready(&[], Some(7), ReadyOutcome::Ready, "Reconciled", "all good");
    let find = |t: &str| out.iter().find(|c| c.type_ == t).unwrap();
    assert_eq!(find("Ready").status, "True");
    assert_eq!(find("Ready").observed_generation, Some(7));
    assert_eq!(find("Reconciling").status, "False");
    assert_eq!(find("Stalled").status, "False");

    // Stalled (terminal) → Ready=False, Stalled=True.
    let out = set_ready(&[], Some(7), ReadyOutcome::Stalled, "Failed", "bad creds");
    let find = |t: &str| out.iter().find(|c| c.type_ == t).unwrap();
    assert_eq!(find("Ready").status, "False");
    assert_eq!(find("Stalled").status, "True");
    assert_eq!(find("Reconciling").status, "False");
}

#[test]
fn ready_outcome_for_phase_maps_every_phase() {
    // Issue #245: the phase→kstatus mapping used at every repository status write.
    use kopiur_api::RepositoryPhase;
    assert_eq!(
        ready_outcome_for_phase(&RepositoryPhase::Ready),
        ReadyOutcome::Ready
    );
    assert_eq!(
        ready_outcome_for_phase(&RepositoryPhase::Failed),
        ReadyOutcome::Stalled
    );
    // Reachable-but-unsettled and retryable-failure phases are Reconciling, never
    // a premature Ready and never a hard Stalled.
    for p in [
        RepositoryPhase::Pending,
        RepositoryPhase::Initializing,
        RepositoryPhase::Degraded,
        // Never Ready (a Flux `wait: true` check must not pass on a phase we
        // cannot read) and never Stalled (it may be progressing under a newer
        // operator) — Reconciling keeps the check waiting, the honest answer.
        RepositoryPhase::Unknown("Upgrading".into()),
    ] {
        assert_eq!(ready_outcome_for_phase(&p), ReadyOutcome::Reconciling);
    }
}

#[test]
fn set_ready_preserves_transition_time_when_unchanged_and_flips_on_change() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
    // Seed Ready=True with a fixed transition time.
    let t0 = Time(k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap());
    let seeded = vec![Condition {
        type_: "Ready".into(),
        status: "True".into(),
        reason: "Reconciled".into(),
        message: "ok".into(),
        last_transition_time: t0.clone(),
        observed_generation: Some(1),
    }];
    // Still Ready → Ready's transition time is preserved (no flip).
    let same = set_ready(&seeded, Some(2), ReadyOutcome::Ready, "Reconciled", "ok2");
    let ready = same.iter().find(|c| c.type_ == "Ready").unwrap();
    assert_eq!(ready.last_transition_time, t0, "Ready time moved on no-op");
    assert_eq!(ready.observed_generation, Some(2));

    // Flip to Stalled → Ready's status changes to False, so its time advances.
    let flipped = set_ready(&seeded, Some(2), ReadyOutcome::Stalled, "Failed", "boom");
    let ready = flipped.iter().find(|c| c.type_ == "Ready").unwrap();
    assert_ne!(ready.last_transition_time, t0, "Ready time must flip");
    assert_eq!(ready.status, "False");
}

// --- upsert_condition ---------------------------------------------------

#[test]
fn upsert_condition_inserts_new_and_preserves_others() {
    let other = Condition {
        type_: "Ready".into(),
        status: "True".into(),
        reason: "Ok".into(),
        message: "ready".into(),
        last_transition_time: Time(k8s_openapi::jiff::Timestamp::now()),
        observed_generation: Some(1),
    };
    let out = upsert_condition(
        std::slice::from_ref(&other),
        "MaintenanceConfigured",
        false,
        "MaintenanceNotConfigured",
        "no maintenance",
        Some(2),
    );
    assert_eq!(out.len(), 2);
    // Pre-existing condition is untouched.
    assert!(out.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
    let m = out
        .iter()
        .find(|c| c.type_ == "MaintenanceConfigured")
        .unwrap();
    assert_eq!(m.status, "False");
    assert_eq!(m.reason, "MaintenanceNotConfigured");
    assert_eq!(m.observed_generation, Some(2));
}

#[test]
fn upsert_condition_preserves_transition_time_when_status_unchanged() {
    let t0 = Time(k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap());
    let existing = vec![Condition {
        type_: "MaintenanceConfigured".into(),
        status: "False".into(),
        reason: "MaintenanceNotConfigured".into(),
        message: "old".into(),
        last_transition_time: t0.clone(),
        observed_generation: Some(1),
    }];
    // Same status (still False) -> timestamp must NOT move, but message updates.
    let out = upsert_condition(
        &existing,
        "MaintenanceConfigured",
        false,
        "MaintenanceNotConfigured",
        "new message",
        Some(2),
    );
    let m = &out[0];
    assert_eq!(m.last_transition_time, t0, "timestamp moved on no-op");
    assert_eq!(m.message, "new message");
    assert_eq!(m.observed_generation, Some(2));
}

#[test]
fn upsert_condition_bumps_transition_time_on_flip() {
    let t0 = Time(k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap());
    let existing = vec![Condition {
        type_: "MaintenanceConfigured".into(),
        status: "False".into(),
        reason: "MaintenanceNotConfigured".into(),
        message: "old".into(),
        last_transition_time: t0.clone(),
        observed_generation: Some(1),
    }];
    // Flip False -> True: timestamp must advance.
    let out = upsert_condition(
        &existing,
        "MaintenanceConfigured",
        true,
        "MaintenanceConfigured",
        "now configured",
        Some(2),
    );
    let m = &out[0];
    assert_eq!(m.status, "True");
    assert_ne!(
        m.last_transition_time, t0,
        "timestamp did not advance on flip"
    );
}

#[test]
fn upsert_condition_is_order_stable() {
    // Re-upserting an existing condition must keep its POSITION, not move it to
    // the end. The old filter-out-then-append shape reordered the array on every
    // call, so a reconcile upserting `Bootstrapped` then `MaintenanceConfigured`
    // flipped the order on every pass — each status patch was a real write
    // (resourceVersion bump → watch event → re-reconcile) and the repository
    // controllers hot-looped at ~30 reconciles/s per object.
    let t0 = Time(k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap());
    let cond = |type_: &str| Condition {
        type_: type_.into(),
        status: "True".into(),
        reason: "Ok".into(),
        message: "m".into(),
        last_transition_time: t0.clone(),
        observed_generation: Some(1),
    };
    let existing = vec![cond("Bootstrapped"), cond("MaintenanceConfigured")];
    let out = upsert_condition(&existing, "Bootstrapped", true, "Ok", "m", Some(1));
    assert_eq!(
        out, existing,
        "no-op upsert of an existing condition must be byte-identical (incl. order)"
    );

    // A NEW type still appends.
    let out = upsert_condition(&existing, "Ready", true, "Ok", "m", Some(1));
    assert_eq!(
        out.iter().map(|c| c.type_.as_str()).collect::<Vec<_>>(),
        ["Bootstrapped", "MaintenanceConfigured", "Ready"]
    );
}

#[test]
fn repeated_bootstrap_then_maintenance_upserts_converge() {
    // Regression for the ClusterRepository reconcile hot-loop: simulate the real
    // per-reconcile sequence — upsert `Bootstrapped` (repository::bootstrap::finalize, shared by both kinds)
    // then `MaintenanceConfigured` (ensure_maintenance) — twice over. Pass 2 must
    // produce exactly pass 1's array, i.e. the status merge-patch is a no-op and
    // the reconciler does not re-trigger itself.
    let pass = |base: &[Condition]| {
        let conds = upsert_condition(base, "Bootstrapped", true, "Bootstrapped", "ok", Some(3));
        upsert_condition(
            &conds,
            "MaintenanceConfigured",
            true,
            "MaintenanceConfigured",
            "managed",
            Some(3),
        )
    };
    let first = pass(&[]);
    let second = pass(&first);
    assert_eq!(second, first, "identical reconcile pass churned conditions");
    // And the merge-patch predicate agrees: the second pass writes nothing.
    let current = serde_json::json!({ "conditions": first });
    let desired = serde_json::json!({ "conditions": second });
    assert!(
        status_patch_is_noop(Some(&current), &desired),
        "steady-state condition patch must be a server-side no-op"
    );
}

// --- the mover path's credential version (#798) ---------------------------

/// The backfill is for one case only: Ready for the current generation with no
/// version recorded. Anything else either has a version already or has no
/// proven connect to record one for.
#[test]
fn credential_backfill_is_due_only_for_a_ready_current_unrecorded_repository() {
    use kopiur_api::RepositoryPhase as P;
    assert!(credential_backfill_due(
        Some(&P::Ready),
        Some(3),
        Some(3),
        None
    ));
    assert!(
        credential_backfill_due(Some(&P::Ready), Some(3), Some(3), Some("")),
        "an empty version is no version"
    );

    assert!(
        !credential_backfill_due(Some(&P::Ready), Some(3), Some(3), Some("8841")),
        "already recorded: a mover connect's own stamp is never overwritten here"
    );
    assert!(
        !credential_backfill_due(Some(&P::Ready), Some(2), Some(3), None),
        "the spec changed since the connect: a re-bootstrap will record it"
    );
    assert!(
        !credential_backfill_due(Some(&P::Ready), None, Some(3), None),
        "no observed generation"
    );
    assert!(
        !credential_backfill_due(Some(&P::Ready), None, None, None),
        "no generation at all must not read as current"
    );
    for phase in [
        P::Pending,
        P::Initializing,
        P::Degraded,
        P::Failed,
        P::Unknown("Future".into()),
    ] {
        assert!(
            !credential_backfill_due(Some(&phase), Some(3), Some(3), None),
            "{phase:?} is not a proven connect"
        );
    }
    assert!(!credential_backfill_due(None, Some(3), Some(3), None));
}

/// Two condition writers in one reconcile must not erase each other.
///
/// A `status.conditions` patch REPLACES the whole array. `assess_backup_security_context` and
/// `report_inherit_outcome` both run in a single Snapshot reconcile, and both build their array
/// with `upsert_condition`. If the second builds from the object as it looked at the START of
/// the reconcile, it drops whatever the first just wrote — silently.
///
/// This is not hypothetical: it is exactly what made the e2e regression guard PASS against a
/// deliberately-reintroduced `SecurityContextCompatible=True` bug. The `True` was written, then
/// wiped by the InheritPinnedNoUid write moments later, so the guard saw no `True` and was
/// green for the wrong reason. The fix is that the second writer re-reads the live object; this
/// test pins the property that makes that necessary.
#[test]
fn upsert_from_stale_conditions_drops_a_concurrent_write() {
    use crate::io::upsert_condition;

    // Reconcile starts: no conditions.
    let at_reconcile_start: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> = vec![];

    // Writer 1 (assess) patches SecurityContextCompatible=True.
    let after_first = upsert_condition(
        &at_reconcile_start,
        "SecurityContextCompatible",
        true,
        "SecurityContextCompatible",
        "the mover's uid matches",
        Some(1),
    );
    assert_eq!(after_first.len(), 1);

    // Writer 2 building from the STALE snapshot — the bug.
    let stale = upsert_condition(
        &at_reconcile_start,
        "SecurityContextInherited",
        false,
        "InheritOverridden",
        "explicit uid displaced the inherited one",
        Some(1),
    );
    assert!(
        !stale.iter().any(|c| c.type_ == "SecurityContextCompatible"),
        "building from the reconcile-start copy DROPS the first writer's condition — this is \
         why the second writer must re-read the live object"
    );

    // Writer 2 building from what is actually on the object — correct.
    let fresh = upsert_condition(
        &after_first,
        "SecurityContextInherited",
        false,
        "InheritOverridden",
        "explicit uid displaced the inherited one",
        Some(1),
    );
    assert_eq!(fresh.len(), 2, "both conditions must survive");
    assert!(
        fresh
            .iter()
            .any(|c| c.type_ == "SecurityContextCompatible" && c.status == "True")
    );
    assert!(
        fresh
            .iter()
            .any(|c| c.type_ == "SecurityContextInherited" && c.status == "False")
    );
}

// --- ready_unchanged (the shared Ready transition guard) -----------------

#[test]
fn ready_unchanged_per_outcome() {
    let ready = set_ready(&[], Some(1), ReadyOutcome::Ready, "Replicated", "ok");
    assert!(ready_unchanged(&ready, ReadyOutcome::Ready, "Replicated"));
    assert!(
        !ready_unchanged(&ready, ReadyOutcome::Ready, "Other"),
        "reason change"
    );
    assert!(
        !ready_unchanged(&ready, ReadyOutcome::Reconciling, "Replicated"),
        "status change"
    );

    let reconciling = set_ready(&[], Some(1), ReadyOutcome::Reconciling, "Waiting", "m");
    assert!(ready_unchanged(
        &reconciling,
        ReadyOutcome::Reconciling,
        "Waiting"
    ));
    // Reconciling and Stalled both write Ready=False: same reason ⇒ unchanged
    // (the guard compares the Ready condition only, as every caller did).
    assert!(ready_unchanged(
        &reconciling,
        ReadyOutcome::Stalled,
        "Waiting"
    ));
    let stalled = set_ready(&[], Some(1), ReadyOutcome::Stalled, "Broken", "m");
    assert!(ready_unchanged(&stalled, ReadyOutcome::Stalled, "Broken"));
    assert!(!ready_unchanged(&stalled, ReadyOutcome::Ready, "Broken"));

    assert!(
        !ready_unchanged(&[], ReadyOutcome::Reconciling, "Waiting"),
        "no Ready yet"
    );
}

// --- ready_set_current (the full Ready/Reconciling/Stalled no-op guard) ---

#[test]
fn ready_set_current_needs_every_companion_and_the_generation() {
    let stalled = set_ready(&[], Some(2), ReadyOutcome::Stalled, "Broken", "m");
    assert!(ready_set_current(
        &stalled,
        Some(2),
        ReadyOutcome::Stalled,
        "Broken"
    ));
    assert!(
        !ready_set_current(&stalled, Some(3), ReadyOutcome::Stalled, "Broken"),
        "a newer generation is a change"
    );
    // Reconciling and Stalled share Ready=False but differ in the companions.
    assert!(!ready_set_current(
        &stalled,
        Some(2),
        ReadyOutcome::Reconciling,
        "Broken"
    ));
    // Only Ready left (an array-replacing writer dropped the companions).
    let ready_only: Vec<_> = stalled.into_iter().filter(|c| c.type_ == "Ready").collect();
    assert!(ready_unchanged(
        &ready_only,
        ReadyOutcome::Stalled,
        "Broken"
    ));
    assert!(!ready_set_current(
        &ready_only,
        Some(2),
        ReadyOutcome::Stalled,
        "Broken"
    ));
}
