use super::*;

#[test]
fn claim_class_is_exhaustive_over_every_claim_phase() {
    use RestoreClaimPhase as P;
    use kopiur_api::common::PhaseLabel;
    // Driven off ALL, so a new claim phase must be classified deliberately.
    let classified: Vec<(&str, ClaimClass)> = P::ALL
        .iter()
        .map(|p| (p.label(), claim_class(Some(p))))
        .collect();
    assert_eq!(
        classified,
        [
            ("Pending", ClaimClass::InFlight),
            ("Populating", ClaimClass::InFlight),
            ("Rebinding", ClaimClass::InFlight),
            ("Populated", ClaimClass::Populated),
            ("AlreadyBound", ClaimClass::AlreadyBound),
            ("Failed", ClaimClass::Failed),
        ]
    );
    // An unobserved record and an unreadable phase are both IN FLIGHT — never
    // settled, so a newer operator's claim cannot make the Restore report
    // `Completed` over work that may still be running.
    assert_eq!(claim_class(None), ClaimClass::InFlight);
    assert_eq!(
        claim_class(Some(&P::Unknown("Quiescing".into()))),
        ClaimClass::InFlight
    );
}

#[test]
fn aggregate_covers_the_four_states_of_a_fan_out() {
    use RestoreClaimPhase as P;

    // Nothing claims the populator yet.
    assert_eq!(
        aggregate_claims(&BTreeMap::new()),
        ClaimsAggregate::NoClaims
    );
    assert_eq!(
        aggregate_phase(&ClaimsAggregate::NoClaims),
        RestorePhase::Pending
    );

    // Every claim settled, none failed → the Restore completed.
    let all = claims(&[
        ("a", claim(Some(P::Populated), Some("RestoreSucceeded"))),
        (
            "b",
            claim(Some(P::AlreadyBound), Some("TargetAlreadyBound")),
        ),
    ]);
    let agg = aggregate_claims(&all);
    let ClaimsAggregate::AllSettled(t) = &agg else {
        panic!("expected AllSettled, got {agg:?}");
    };
    assert_eq!((t.total, t.populated, t.already_bound), (2, 1, 1));
    assert_eq!(aggregate_phase(&agg), RestorePhase::Completed);

    // A mover running → `Restoring`.
    let running = claims(&[
        ("a", claim(Some(P::Populated), Some("RestoreSucceeded"))),
        ("b", claim(Some(P::Populating), Some("PopulatingPrimePvc"))),
    ]);
    let agg = aggregate_claims(&running);
    assert!(matches!(agg, ClaimsAggregate::InFlight(_)));
    assert_eq!(aggregate_phase(&agg), RestorePhase::Restoring);

    // …and a rebind outstanding counts as active too.
    let rebinding = claims(&[("a", claim(Some(P::Rebinding), None))]);
    assert_eq!(
        aggregate_phase(&aggregate_claims(&rebinding)),
        RestorePhase::Restoring
    );

    // Everything merely WAITING → `Pending`, not `Restoring`: nothing of ours is
    // running, and reporting `Restoring` over an unscheduled claimant would make
    // a stuck fan-out look busy.
    let waiting = claims(&[
        ("a", claim(Some(P::Pending), Some("AwaitingPodSchedule"))),
        ("b", claim(None, None)),
    ]);
    let agg = aggregate_claims(&waiting);
    assert!(matches!(agg, ClaimsAggregate::InFlight(_)));
    assert_eq!(aggregate_phase(&agg), RestorePhase::Pending);

    // One failure stalls the Restore even while siblings still run.
    let mixed = claims(&[
        ("a", claim(Some(P::Populated), Some("RestoreSucceeded"))),
        ("b", claim(Some(P::Populating), Some("PopulatingPrimePvc"))),
        ("c", claim(Some(P::Failed), Some("MoverJobFailed"))),
    ]);
    let agg = aggregate_claims(&mixed);
    let ClaimsAggregate::Failed(t) = &agg else {
        panic!("expected Failed, got {agg:?}");
    };
    assert_eq!(t.failed, [("c".to_string(), "MoverJobFailed".to_string())]);
    assert_eq!(t.in_flight, ["b".to_string()]);
    assert_eq!(aggregate_phase(&agg), RestorePhase::Failed);
    // kstatus follows from the phase, through the unchanged mapping.
    assert_eq!(
        restore_ready_outcome(&aggregate_phase(&agg)),
        crate::io::ReadyOutcome::Stalled
    );
    assert_eq!(
        restore_ready_outcome(&aggregate_phase(&aggregate_claims(&all))),
        crate::io::ReadyOutcome::Ready
    );

    // An unreadable claim phase never settles the Restore.
    let unknown = claims(&[
        ("a", claim(Some(P::Populated), None)),
        ("b", claim(Some(P::Unknown("Quiescing".into())), None)),
    ]);
    assert_eq!(
        aggregate_phase(&aggregate_claims(&unknown)),
        RestorePhase::Pending
    );
}

#[test]
fn claims_summary_names_the_counts_the_stragglers_and_the_failures() {
    use RestoreClaimPhase as P;
    let mixed = claims(&[
        ("a", claim(Some(P::Populated), Some("RestoreSucceeded"))),
        ("b", claim(Some(P::Populated), Some("RestoreSucceeded"))),
        ("c", claim(Some(P::Populating), Some("PopulatingPrimePvc"))),
        ("d", claim(Some(P::Failed), Some("MoverJobFailed"))),
    ]);
    let (reason, message) = claims_summary(&aggregate_claims(&mixed));
    assert_eq!(reason, crate::consts::RESTORE_CLAIM_FAILED_REASON);
    assert!(message.starts_with("2/4 claims settled"), "{message}");
    assert!(message.contains("populated: 2"), "{message}");
    // "in flight", not "populating": the list carries Pending claims too.
    assert!(message.contains("in flight: c"), "{message}");
    assert!(message.contains("failed: d (MoverJobFailed)"), "{message}");
    // The fix a human acts on: siblings keep going, re-create the failed claim.
    assert!(
        message.contains("re-create the failed claiming PVC"),
        "{message}"
    );

    // The healthy states carry the reasons the pre-#443 single-claim path used,
    // so `kubectl describe` reads the same for a one-PVC populator.
    let (reason, message) = claims_summary(&aggregate_claims(&claims(&[(
        "a",
        claim(Some(P::Populated), None),
    )])));
    assert_eq!(reason, crate::consts::RESTORE_POPULATED_REASON);
    assert_eq!(message, "1/1 claims settled; populated: 1");

    let (reason, _) = claims_summary(&aggregate_claims(&claims(&[(
        "a",
        claim(Some(P::Populating), None),
    )])));
    assert_eq!(reason, crate::consts::POPULATING_PRIME_PVC_REASON);

    // An already-bound no-op is counted separately from a real populate — saying
    // "1/1 populated" over a claim nothing was written to would be a lie.
    let (_, message) = claims_summary(&aggregate_claims(&claims(&[(
        "a",
        claim(Some(P::AlreadyBound), None),
    )])));
    // Counted as SETTLED (it is a success) but never as populated — saying
    // "1/1 populated" over a claim nothing was written to would be a lie, and
    // "0/1 settled" beside Ready=True reads as a contradiction.
    assert_eq!(message, "1/1 claims settled; already bound: 1");

    // Zero claims points at the missing dataSourceRef, and says the window has
    // not started.
    let (reason, message) = claims_summary(&ClaimsAggregate::NoClaims);
    assert_eq!(reason, crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON);
    assert!(message.contains("dataSourceRef"), "{message}");
    assert!(message.contains("has not started"), "{message}");
}

#[test]
fn claim_drive_has_exactly_three_outcomes() {
    use RestoreClaimPhase as P;
    // No record yet → drive it.
    assert_eq!(claim_drive(None, "live", false), ClaimDrive::Drive);

    // Record for a DELETED claimant → re-arm, naming the dead uid so its prime
    // PVC / Job / PV can be reaped under it.
    let stale = RestoreClaimStatus {
        uid: Some("dead".into()),
        phase: Some(P::Populated),
        ..Default::default()
    };
    assert_eq!(
        claim_drive(Some(&stale), "live", false),
        ClaimDrive::ReArm {
            stale_uid: "dead".into()
        }
    );

    // Terminal under the LIVE uid → settled, for all three terminal phases. A
    // `Failed` claim is UNBOUND with its prime still present, so a "bound and no
    // prime" test would re-drive it forever on the 120s cadence.
    for phase in [P::Populated, P::AlreadyBound, P::Failed] {
        let settled = RestoreClaimStatus {
            uid: Some("live".into()),
            phase: Some(phase.clone()),
            ..Default::default()
        };
        assert_eq!(
            claim_drive(Some(&settled), "live", false),
            ClaimDrive::Settled
        );
    }

    // Non-terminal under the live uid → drive.
    for phase in [
        None,
        Some(P::Pending),
        Some(P::Populating),
        Some(P::Rebinding),
    ] {
        let live = RestoreClaimStatus {
            uid: Some("live".into()),
            phase,
            ..Default::default()
        };
        assert_eq!(claim_drive(Some(&live), "live", false), ClaimDrive::Drive);
    }
    // An unreadable phase is driven, never settled.
    let unknown = RestoreClaimStatus {
        uid: Some("live".into()),
        phase: Some(P::Unknown("Quiescing".into())),
        ..Default::default()
    };
    assert_eq!(
        claim_drive(Some(&unknown), "live", false),
        ClaimDrive::Drive
    );

    // A record with no uid has nothing to reap: drive rather than re-arm.
    let uidless = RestoreClaimStatus {
        uid: None,
        phase: Some(P::Pending),
        ..Default::default()
    };
    assert_eq!(
        claim_drive(Some(&uidless), "live", false),
        ClaimDrive::Drive
    );
}

#[test]
fn claim_reason_vocabulary_round_trips_and_a_hijack_or_an_unreadable_reason_blocks_the_reaper() {
    // Every reason parses back to itself, so a write and a later compare cannot
    // drift.
    for r in ClaimReason::ALL {
        assert_eq!(ClaimReason::parse(r.as_str()), Some(*r), "{}", r.as_str());
    }
    // Labels are unique — two reasons sharing a string would make `parse`
    // silently answer the wrong one.
    let mut labels: Vec<&str> = ClaimReason::ALL.iter().map(|r| r.as_str()).collect();
    let count = labels.len();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), count, "claim reasons must be unique");

    // The one destructive decision: a hijacked populate's prime PVC holds
    // HALF-WRITTEN data and must survive the reaper. Before #443 what protected
    // it was the whole populator short-circuiting on `Failed` at the guard.
    assert!(!ClaimReason::PopulateHijacked.artifacts_reapable());
    assert!(!claim_artifacts_reapable(Some(
        crate::consts::POPULATE_HIJACKED_REASON
    )));
    for r in ClaimReason::ALL
        .iter()
        .filter(|r| **r != ClaimReason::PopulateHijacked)
    {
        assert!(r.artifacts_reapable(), "{} must be reapable", r.as_str());
        assert!(claim_artifacts_reapable(Some(r.as_str())));
    }
    // Wave 2, finding 7 — FAIL CLOSED on a reason this build cannot read. An
    // absent reason is a half-written or hand-patched record; an unknown string
    // is a NEWER operator's vocabulary, which may well be its own "keep the
    // prime" case. Deleting a prime PVC on a guess is irreversible, so neither
    // is reaped automatically: a human deletes `prime-<uid>` by hand.
    assert!(!claim_artifacts_reapable(None));
    assert!(!claim_artifacts_reapable(Some("")));
    assert!(!claim_artifacts_reapable(Some("SomethingNewerWrote")));
    // …and the settled-sweep gate inherits the same answer.
    for reason in [None, Some("SomethingNewerWrote")] {
        let record = RestoreClaimStatus {
            uid: Some("u1".into()),
            phase: Some(kopiur_api::RestoreClaimPhase::Populated),
            reason: reason.map(str::to_string),
            ..Default::default()
        };
        assert!(
            !settled_artifacts_reapable(&record),
            "reason={reason:?} must never be swept automatically"
        );
    }
}

/// Every field of `RestoreClaimStatus` has exactly one owner list.
///
/// `claim_merge_body` nulls a controller-owned key that a pass drops and strips
/// the mover-owned ones. A field in neither list is silently never nulled (a
/// re-created PVC would inherit the dead claimant's value); a field in both is
/// written by two owners. This fails as soon as a field is added to the struct
/// without deciding who owns it.
#[test]
fn every_claim_status_key_has_exactly_one_owner() {
    use kopiur_api::common::FailureBlock;
    // A record with EVERY field set, so each one serializes.
    let full = kopiur_api::RestoreClaimStatus {
        uid: Some("u".into()),
        phase: Some(RestoreClaimPhase::Pending),
        reason: Some("r".into()),
        message: Some("m".into()),
        source_path: Some("/p".into()),
        resolved: Some(Default::default()),
        pvc_prime: Some("prime".into()),
        job: Some("job".into()),
        wait_started_at: Some("t".into()),
        observed_at: Some("t".into()),
        log_tail: Some("l".into()),
        failure: Some(FailureBlock {
            kopia_error_class: "RepositoryUnavailable".into(),
            message: "m".into(),
            stderr_tail: None,
            exit_code: None,
            retry_recommended: true,
            op: None,
        }),
        retry: Some(Default::default()),
    };
    let serde_json::Value::Object(wire) = serde_json::to_value(&full).unwrap() else {
        panic!("a claim record serializes to an object");
    };
    let owned: Vec<&str> = plan::claim_key_ownership().concat();
    for key in wire.keys() {
        let owners = owned.iter().filter(|k| *k == key).count();
        assert_eq!(
            owners, 1,
            "claim key `{key}` is in {owners} ownership lists; add it to exactly one of \
             CLAIM_CONTROLLER_KEYS / CLAIM_MOVER_KEYS / CLAIM_SHARED_KEYS in plan/claim_record.rs"
        );
    }
    for key in &owned {
        assert!(
            wire.contains_key(*key),
            "ownership list names `{key}`, which is not a field"
        );
    }
}
