use super::*;

/// A legacy (pre-fan-out) `Restore` status: top-level phase + a `Ready`
/// condition, with an optional pinned resolution and wait anchor.
fn legacy_status(phase: &str, reason: &str) -> kopiur_api::RestoreStatus {
    serde_json::from_value(serde_json::json!({
        "phase": phase,
        "waitStartedAt": "2026-01-01T00:00:00Z",
        "target": { "pvcPrime": "prime-old" },
        "resolved": {
            "resolution": "Snapshot",
            "kopiaSnapshotID": "k1",
            "identity": { "username": "app", "hostname": "ns", "sourcePath": "/pvc/data" },
        },
        "conditions": [{
            "type": "Ready", "status": "True", "reason": reason, "message": "legacy message",
            "lastTransitionTime": "2026-01-01T00:00:00Z",
        }],
    }))
    .expect("legacy status parses")
}

#[test]
fn adopt_legacy_claim_maps_the_whole_legacy_reason_vocabulary() {
    use RestoreClaimPhase as P;
    // The upgrade path: an existing single-PVC populator keeps working with zero
    // spec change. The phase is keyed on the top-level PHASE first, with the
    // Ready reason used only to tell `Completed`'s three situations apart.
    let cases: &[(&str, &str, P)] = &[
        // Completed: a genuine success and a deploy-or-restore are Populated…
        ("Completed", "RestoreSucceeded", P::Populated),
        ("Completed", "NoSnapshotContinue", P::Populated),
        // …the #233 no-op is AlreadyBound…
        ("Completed", "TargetAlreadyBound", P::AlreadyBound),
        // …and the legacy STUCK orphan still needs driving.
        ("Completed", "PopulatingPrimePvc", P::Populating),
        // Failures keep their reason and stay Failed.
        ("Failed", "MoverJobFailed", P::Failed),
        ("Failed", "MoverPodWedged", P::Failed),
        ("Failed", "PopulateHijacked", P::Failed),
        ("Failed", "SnapshotNotFound", P::Failed),
        // In-flight and waiting shapes.
        ("Restoring", "PopulatingPrimePvc", P::Populating),
        ("Restoring", "NoSnapshotContinue", P::Populating),
        ("Pending", "AwaitingPvcDataSourceRef", P::Pending),
        ("Pending", "AwaitingPodSchedule", P::Pending),
        ("Pending", "WaitingForSnapshot", P::Pending),
        ("Pending", "RepositoryNotReady", P::Pending),
        ("Pending", "RestoreReferentMissing", P::Pending),
        ("Resolving", "SourceResolved", P::Pending),
        ("Resolving", "ClaimRecreated", P::Pending),
        // A phase this build cannot read is driven, not settled.
        ("Quiescing", "SourceResolved", P::Pending),
    ];
    for (phase, reason, expected) in cases {
        let adopted = adopt_legacy_claim(&legacy_status(phase, reason), &claimant("u1"), None)
            .unwrap_or_else(|| panic!("{phase}/{reason} must adopt"));
        assert_eq!(
            adopted.phase.as_ref(),
            Some(expected),
            "{phase} + {reason} adopted as {:?}",
            adopted.phase
        );
        // The legacy reason is KEPT verbatim, so a `RestoreSucceeded` legacy is
        // never relabeled `TargetAlreadyBound` (which would tell the user no
        // restore ever ran).
        assert_eq!(adopted.reason.as_deref(), Some(*reason));
        assert_eq!(adopted.message.as_deref(), Some("legacy message"));
        // The pin, the wait anchor, the prime and the path all carry over, so the
        // adopted claim never re-resolves or restarts its window.
        assert_eq!(adopted.uid.as_deref(), Some("u1"));
        assert_eq!(
            adopted.wait_started_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(adopted.pvc_prime.as_deref(), Some("prime-old"));
        assert_eq!(adopted.source_path.as_deref(), Some("/pvc/data"));
        assert_eq!(
            adopted
                .resolved
                .and_then(|r| r.kopia_snapshot_id)
                .as_deref(),
            Some("k1")
        );
        // Mover-owned fields are never seeded by a controller-side adoption.
        assert_eq!(adopted.observed_at, None);
        assert_eq!(adopted.log_tail, None);
        assert_eq!(adopted.failure, None);
    }
}

#[test]
fn adopt_legacy_claim_only_fires_on_a_legacy_shaped_status() {
    use RestoreClaimPhase as P;
    // Already fanned out → nothing to adopt (adopting would overwrite live
    // records with the legacy top-level state).
    let mut fanned = legacy_status("Completed", "RestoreSucceeded");
    fanned
        .claims
        .insert("data".into(), claim(Some(P::Populated), None));
    assert_eq!(adopt_legacy_claim(&fanned, &claimant("u1"), None), None);

    // No phase at all now ADOPTS (#443 final review, Important 2). It used to
    // return `None` on the theory that a phase-less status is a brand-new
    // `Restore` — but a brand-new `Restore` no longer reaches this function at
    // all: [`legacy_adoption`] answers `No` for it. The only caller that gets
    // here with no phase is the upgrade window, where the old operator created
    // the prime and the `{restore}-populate` Job and died before its first
    // status patch. Refusing there drives the claim `Fresh` and puts a SECOND
    // mover into that prime.
    let fresh = kopiur_api::RestoreStatus::default();
    let adopted_fresh = adopt_legacy_claim(&fresh, &claimant("u1"), Some("r-populate"))
        .expect("the upgrade window adopts on the prime signal");
    assert_eq!(
        adopted_fresh.phase,
        Some(P::Pending),
        "drive it, do not settle it"
    );
    assert_eq!(adopted_fresh.job.as_deref(), Some("r-populate"));

    // An in-flight legacy populate is driven under ITS OWN Job name, so a second
    // mover is never launched into the same prime PVC.
    let adopted = adopt_legacy_claim(
        &legacy_status("Restoring", "PopulatingPrimePvc"),
        &claimant("u1"),
        Some("r-populate"),
    )
    .expect("adopts");
    assert_eq!(adopted.job.as_deref(), Some("r-populate"));
    // …and when no legacy Job exists, the claim gets a fresh one.
    let adopted = adopt_legacy_claim(
        &legacy_status("Restoring", "PopulatingPrimePvc"),
        &claimant("u1"),
        None,
    )
    .expect("adopts");
    assert_eq!(adopted.job, None);
}

#[test]
fn claim_pinned_decision_keeps_all_four_arms_of_the_restore_level_one() {
    use RestoreClaimPhase as P;
    let with_resolved = |v: serde_json::Value| RestoreClaimStatus {
        resolved: Some(serde_json::from_value(v).expect("resolved parses")),
        ..Default::default()
    };

    // A pinned `NoSnapshot` reads as "deliberately empty" — a snapshot that
    // appeared later must never retarget it.
    assert_eq!(
        claim_pinned_decision(&with_resolved(
            serde_json::json!({ "resolution": "NoSnapshot" })
        )),
        Some(Resolution::Empty)
    );
    // A pinned id wins, with or without the newer `resolution` field (a legacy
    // pin written before it existed still reads).
    for v in [
        serde_json::json!({ "resolution": "Snapshot", "kopiaSnapshotID": "k9" }),
        serde_json::json!({ "kopiaSnapshotID": "k9" }),
    ] {
        assert_eq!(
            claim_pinned_decision(&with_resolved(v)),
            Some(Resolution::Snapshot("k9".into()))
        );
    }
    // A `resolved` block with neither falls through to a fresh resolution.
    assert_eq!(
        claim_pinned_decision(&with_resolved(serde_json::json!({}))),
        None
    );

    // Unpinned + `Populated`: the pre-fix `Continue` arm completed without
    // pinning, so back-fill "empty" rather than re-resolve.
    assert_eq!(
        claim_pinned_decision(&claim(Some(P::Populated), None)),
        Some(Resolution::Empty)
    );
    // Unpinned + `AlreadyBound` is the #233 carve-out: that claim never ran a
    // mover, so back-filling `NoSnapshot` would make a later, legitimate
    // re-creation of the claiming PVC come up EMPTY instead of restoring.
    assert_eq!(
        claim_pinned_decision(&claim(Some(P::AlreadyBound), None)),
        None
    );
    // Every other unpinned state resolves now.
    for p in [
        None,
        Some(P::Pending),
        Some(P::Populating),
        Some(P::Rebinding),
        Some(P::Failed),
        Some(P::Unknown("Quiescing".into())),
    ] {
        assert_eq!(claim_pinned_decision(&claim(p, None)), None);
    }
}

#[test]
fn claim_merge_body_nulls_vanished_controller_keys_and_never_names_mover_keys() {
    use RestoreClaimPhase as P;
    let prev = RestoreClaimStatus {
        uid: Some("u1".into()),
        phase: Some(P::Populating),
        reason: Some("PopulatingPrimePvc".into()),
        message: Some("m".into()),
        source_path: Some("/pvc/data".into()),
        pvc_prime: Some("prime-u1".into()),
        job: Some("r-populate-abc".into()),
        wait_started_at: Some("2026-01-01T00:00:00Z".into()),
        // Mover-owned values already on the object.
        observed_at: Some("2026-01-01T00:05:00Z".into()),
        log_tail: Some("Restore completed".into()),
        ..Default::default()
    };
    // The claim settles: the prime, Job and wait anchor are gone.
    let next = RestoreClaimStatus {
        uid: Some("u1".into()),
        phase: Some(P::Populated),
        reason: Some("RestoreSucceeded".into()),
        message: Some("done".into()),
        source_path: Some("/pvc/data".into()),
        ..Default::default()
    };
    let body = claim_merge_body(Some(&prev), &next);
    assert_eq!(body["phase"], "Populated");
    assert_eq!(body["reason"], "RestoreSucceeded");
    // Explicit nulls: a merge patch removes only the keys it NAMES, and every
    // field is `skip_serializing_if`, so a `None` would leave a reaped prime and
    // a spent anchor standing forever.
    for key in ["pvcPrime", "job", "waitStartedAt"] {
        assert_eq!(body[key], serde_json::Value::Null, "{key} in {body}");
    }
    // Mover-owned keys are NEVER named — not written, not nulled — so a
    // controller pass can never blank what this claim's own mover wrote.
    for key in ["observedAt", "logTail", "failure"] {
        assert!(body.get(key).is_none(), "{key} must be absent: {body}");
    }

    // A brand-new record nulls nothing.
    let body = claim_merge_body(None, &next);
    assert!(
        !body.as_object().unwrap().values().any(|v| v.is_null()),
        "{body}"
    );

    // A controller-pinned `resolved` IS written…
    let pinned = RestoreClaimStatus {
        resolved: Some(
            serde_json::from_value(serde_json::json!({ "kopiaSnapshotID": "k9" }))
                .expect("resolved parses"),
        ),
        ..next.clone()
    };
    assert_eq!(
        claim_merge_body(Some(&prev), &pinned)["resolved"]["kopiaSnapshotID"],
        "k9"
    );
    // …but a pin the controller does not carry this pass is never NULLED: the
    // mover writes `resolved` too, and a claim's pin is durable.
    let prev_pinned = RestoreClaimStatus {
        resolved: Some(
            serde_json::from_value(serde_json::json!({ "kopiaSnapshotID": "k9" }))
                .expect("resolved parses"),
        ),
        ..prev.clone()
    };
    assert!(
        claim_merge_body(Some(&prev_pinned), &next)
            .get("resolved")
            .is_none(),
        "a mover-written pin must survive a controller pass"
    );
}

#[test]
fn claim_transition_fires_only_on_a_real_phase_or_reason_move() {
    use RestoreClaimPhase as P;
    let populating = claim(Some(P::Populating), Some("PopulatingPrimePvc"));
    // A new record is always a transition.
    assert!(claim_transition(None, &populating));
    // The steady-state heartbeat is not — the Event recorder aggregates
    // identical Events into one object, so a per-pass emit would just spin one
    // Event's `count`.
    assert!(!claim_transition(Some(&populating), &populating));
    // A phase move fires.
    assert!(claim_transition(
        Some(&populating),
        &claim(Some(P::Populated), Some("PopulatingPrimePvc"))
    ));
    // …and so does a reason move under the same phase (Pending/AwaitingPodSchedule
    // → Pending/WaitingForSnapshot is real news).
    assert!(claim_transition(
        Some(&claim(Some(P::Pending), Some("AwaitingPodSchedule"))),
        &claim(Some(P::Pending), Some("WaitingForSnapshot"))
    ));
    // An unreadable phase compares by its stored label, so it neither fires
    // spuriously nor hides a move away from it.
    let unknown = claim(Some(P::Unknown("Quiescing".into())), None);
    assert!(!claim_transition(Some(&unknown), &unknown));
    assert!(claim_transition(
        Some(&unknown),
        &claim(Some(P::Pending), None)
    ));
    // A message-only change does NOT fire: messages carry volatile detail and
    // would inflate Events with no news.
    let chatty = RestoreClaimStatus {
        message: Some("different".into()),
        ..populating.clone()
    };
    assert!(!claim_transition(Some(&populating), &chatty));
}

/// Review wave 2, finding 4 — the claim window is PER CLAIM ONLY. The old
/// fallback to the Restore-level `status.waitStartedAt` made every later
/// sibling's first pass measure `waitTimeout` from the first claimant's anchor,
/// and the missing-snapshot decision is pinned on that same pass — so a claim
/// that appeared after the window had spent was provisioned EMPTY on sight.
/// The top-level anchor is now DirectTarget-only and the populator path never
/// stamps or reads it: `claim_wait_window` takes no `Restore` at all.
#[test]
fn claim_wait_window_is_per_claim_only_and_opens_now_on_the_first_pass() {
    let anchored = RestoreClaimStatus {
        wait_started_at: Some("2026-01-01T00:00:00Z".into()),
        ..Default::default()
    };
    let now = 1_800_000_000_i64;

    // First pass, no record ⇒ Open(now): the caller stamps `now` into the
    // record in this same pass, so the two agree.
    assert_eq!(claim_wait_window(None, now), WaitWindow::Open(now));
    // A record with an anchor ⇒ that anchor, verbatim.
    assert_eq!(
        claim_wait_window(Some(&anchored), now),
        WaitWindow::Open(1_767_225_600)
    );
    // A record with no anchor yet ⇒ now.
    assert_eq!(
        claim_wait_window(Some(&RestoreClaimStatus::default()), now),
        WaitWindow::Open(now)
    );
    // An unparseable anchor falls through rather than panicking.
    let bad = RestoreClaimStatus {
        wait_started_at: Some("yesterday".into()),
        ..Default::default()
    };
    assert_eq!(claim_wait_window(Some(&bad), now), WaitWindow::Open(now));
    // The top-level anchor cannot be consulted: there is no parameter to pass
    // it through. `effective_wait_anchor` (the DirectTarget reader) still
    // honors it, which is the only place it should be read.
    let created = 1_700_000_000_i64;
    assert_eq!(
        effective_wait_anchor(&restore_with_anchor(Some("2025-06-01T00:00:00Z")), created),
        1_748_736_000
    );
}
