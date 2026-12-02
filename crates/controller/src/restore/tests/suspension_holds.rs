use super::*;

// --- #464 round 2: the inherit heal must survive the fan-out's end-of-pass write ----------

/// The populator twin of `snapshot::tests::the_inherit_heal_survives_the_rest_of_the_launch_pass`.
///
/// On the fan-out path the #464 heal is written deep inside `drive_one_claim` (via
/// `run_restore_mover`), and [`fanout_status`] then builds the pass's ONE top-level body.
/// Seeded from `restore.status` — the reconcile-start copy, which is what it used before
/// this fix — that body replaces the conditions array and writes the hold back onto a
/// populator that is restoring successfully; the next pass heals and clobbers it again from
/// its own start-of-pass copy, so `doctor` reports a working restore as blocked forever.
#[test]
fn the_fanout_status_body_preserves_a_healed_inherit_hold() {
    let restore = restore_with_anchor(None);
    let healed = crate::io::inherit_source_heal_conditions(
        &crate::io::upsert_gate(
            &[],
            &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
            "HELD: workloadSelector `app=pg` matched no pod",
            Some(1),
        ),
        Some(1),
    )
    .expect("a standing hold heals");

    let claims = claims_of(&[(
        "data",
        mirror_record(
            kopiur_api::RestoreClaimPhase::Populating,
            crate::consts::POPULATING_PRIME_PVC_REASON,
            "populator: restoring into the prime PVC",
            None,
        ),
    )]);
    let none = std::collections::BTreeMap::new();
    let live_based = fanout_status(&restore, &healed, &none, &claims, &[]);
    let row = |body: &serde_json::Value| -> serde_json::Value {
        body["conditions"]
            .as_array()
            .expect("conditions written")
            .iter()
            .find(|c| c["type"] == kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION)
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    };
    assert_eq!(
        row(&live_based)["status"],
        "True",
        "a LIVE base must carry the heal through the fan-out body: {live_based:#}"
    );

    // The pre-fix shape: the same body over the reconcile-start copy DROPS the healed row
    // entirely (this fixture carries no conditions), so the fan-out patch replaces the array
    // with one that has no record of the resolution at all.
    let stale_based = fanout_status(
        &restore,
        &existing_conditions(&restore),
        &none,
        &claims,
        &[],
    );
    assert_eq!(
        row(&stale_based),
        serde_json::Value::Null,
        "pinning the defect: a stale base erases the heal from the fan-out body"
    );
}

#[test]
fn a_suspended_repository_of_either_kind_holds_a_restore_launch() {
    use crate::io::RepositoryAvailability as A;
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    for kind in [
        RepositoryKind::Repository,
        RepositoryKind::ClusterRepository,
    ] {
        let rref = RepositoryRef {
            kind,
            name: "nas".into(),
            namespace: None,
        };
        assert_eq!(repository_restore_hold(A::Available, &rref, "apps"), None);
        let (reason, _) = repository_restore_hold(A::NotReady, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::RESTORE_REPOSITORY_NOT_READY_REASON);
        let (reason, msg) = repository_restore_hold(A::Suspended, &rref, "apps").expect("held");
        assert_eq!(reason, crate::consts::REPOSITORY_SUSPENDED_REASON);
        assert!(
            msg.contains("nas") && msg.contains("spec.suspend: false"),
            "{msg}"
        );
        // The parked reason round-trips through the claim vocabulary, so a
        // populator claim that mirrors it is read back, not dropped.
        assert_eq!(
            ClaimReason::parse(reason),
            Some(ClaimReason::RepositorySuspended)
        );
    }
}

fn pause_claim(
    phase: kopiur_api::RestoreClaimPhase,
    job: Option<&str>,
    anchor: Option<&str>,
) -> kopiur_api::RestoreClaimStatus {
    kopiur_api::RestoreClaimStatus {
        uid: Some("u".into()),
        phase: Some(phase),
        job: job.map(Into::into),
        wait_started_at: anchor.map(Into::into),
        ..Default::default()
    }
}

/// PR #706 review (Greptile P1): suspending the repository parked a waiting
/// restore but left its `waitStartedAt` where it was, and the window is an
/// ABSOLUTE deadline — so a pause longer than the remaining window made the
/// first pass after the unsuspend apply `onMissingSnapshot` at once (for
/// `fromPolicy`, `Continue`: an EMPTY volume). The paused interval is now
/// excluded: stamp the pause once, and on resume move every still-waiting
/// anchor forward by exactly the time spent suspended.
#[test]
fn a_suspension_does_not_spend_an_open_wait_window() {
    use kopiur_api::RestoreClaimPhase as P;
    let opened = "2026-01-01T00:00:00Z";
    let mut status = kopiur_api::RestoreStatus {
        wait_started_at: Some(opened.into()),
        ..Default::default()
    };
    status.claims.insert(
        "waiting".into(),
        pause_claim(P::Pending, None, Some(opened)),
    );
    status.claims.insert(
        "launched".into(),
        pause_claim(P::Populating, Some("job"), Some(opened)),
    );
    status.claims.insert(
        "done".into(),
        pause_claim(P::Populated, Some("job"), Some(opened)),
    );

    // 10 minutes into a 30-minute window, the repository is suspended: the
    // pause is stamped ONCE …
    let suspended_at = at("2026-01-01T00:10:00Z");
    let stamp = wait_pause_patch(Some(&status), true, suspended_at).expect("stamped");
    assert_eq!(
        stamp,
        serde_json::json!({ "waitPausedAt": suspended_at.to_rfc3339() })
    );
    status.wait_paused_at = Some(suspended_at.to_rfc3339());
    // … and every later suspended pass is byte-stable (no write, no watch event).
    assert_eq!(
        wait_pause_patch(Some(&status), true, at("2026-01-03T00:00:00Z")),
        None
    );

    // Resumed two DAYS later — far past the 30-minute deadline.
    let resumed_at = at("2026-01-03T00:10:00Z");
    let resume = wait_pause_patch(Some(&status), false, resumed_at).expect("resumed");
    let shifted = "2026-01-03T00:00:00+00:00";
    assert_eq!(resume["waitPausedAt"], serde_json::Value::Null);
    assert_eq!(resume["waitStartedAt"], shifted);
    assert_eq!(resume["claims"]["waiting"]["waitStartedAt"], shifted);
    // A claim whose Job already launched keeps the deadline it was dispatched
    // with; a settled claim is never touched.
    assert!(resume["claims"].get("launched").is_none(), "{resume}");
    assert!(resume["claims"].get("done").is_none(), "{resume}");

    // The point of it: the window has exactly the 20 minutes it had left.
    let window = Some("30m");
    let remaining_at_suspend =
        wait_remaining_secs(at(opened).timestamp(), window, suspended_at.timestamp());
    let remaining_at_resume =
        wait_remaining_secs(at(shifted).timestamp(), window, resumed_at.timestamp());
    assert_eq!(remaining_at_suspend, Some(20 * 60));
    assert_eq!(remaining_at_resume, remaining_at_suspend);
    // Pinning the defect: the unshifted anchor would read the window as spent.
    assert_eq!(
        wait_remaining_secs(at(opened).timestamp(), window, resumed_at.timestamp()),
        None
    );
}

/// Nothing to pause or resume ⇒ no write: a restore with no open window is
/// never stamped, and an unsuspended restore with no pause is left alone.
#[test]
fn the_wait_pause_writes_nothing_when_there_is_nothing_to_pause() {
    let now = at("2026-01-01T00:00:00Z");
    assert_eq!(wait_pause_patch(None, true, now), None);
    assert_eq!(
        wait_pause_patch(Some(&kopiur_api::RestoreStatus::default()), true, now),
        None
    );
    let open = kopiur_api::RestoreStatus {
        wait_started_at: Some("2025-12-31T23:00:00Z".into()),
        ..Default::default()
    };
    assert_eq!(wait_pause_patch(Some(&open), false, now), None);
    // A pause stamp with no anchor left to move is still cleared.
    let stale = kopiur_api::RestoreStatus {
        wait_paused_at: Some("2025-12-31T23:30:00Z".into()),
        ..Default::default()
    };
    assert_eq!(
        wait_pause_patch(Some(&stale), false, now),
        Some(serde_json::json!({ "waitPausedAt": null }))
    );
}

/// The carried copy mirrors the pause write, so the fan-out's per-claim
/// records (built from the carried `prev`) write the SHIFTED anchors back,
/// never the reconcile-start ones.
#[test]
fn the_carried_restore_holds_the_shifted_anchors() {
    use kopiur_api::RestoreClaimPhase as P;
    let mut restore = restore_with_anchor(None);
    let mut status = kopiur_api::RestoreStatus {
        wait_paused_at: Some("2026-01-01T00:10:00Z".into()),
        ..Default::default()
    };
    status.claims.insert(
        "waiting".into(),
        pause_claim(P::Pending, None, Some("2026-01-01T00:00:00Z")),
    );
    restore.status = Some(status);
    let patch = wait_pause_patch(restore.status.as_ref(), false, at("2026-01-01T01:10:00Z"))
        .expect("resume");
    let carried = restore_with_status_patch(&restore, &patch);
    let st = carried.status.expect("status");
    assert_eq!(st.wait_paused_at, None);
    assert_eq!(
        st.claims["waiting"].wait_started_at.as_deref(),
        Some("2026-01-01T01:00:00+00:00")
    );
}

/// PR #706 review (Greptile P1): the repository gate only holds a restore that
/// has not launched (`Pending`/`Resolving`). A populator whose first claim
/// started is `Restoring`/`Completed`, so a NEW sibling claim reached its mover
/// with no suspension check at all and launched against a suspended
/// repository. Each claim's FIRST launch is now held while suspended; a claim
/// whose Job already exists, or that is handing its volume over, runs on.
#[test]
fn a_suspended_repository_holds_each_unlaunched_populator_claim() {
    // (The not-Ready variant of the same hold is the next test.)
    use kopiur_api::RestoreClaimPhase as P;
    // A brand-new claimant, and one still waiting (for a snapshot, a
    // scheduling hint, …) without a Job: both are held.
    assert!(claim_awaiting_launch(None));
    assert!(claim_awaiting_launch(Some(&pause_claim(
        P::Pending,
        None,
        None
    ))));
    // A Job exists: the in-flight work is never re-gated.
    assert!(!claim_awaiting_launch(Some(&pause_claim(
        P::Pending,
        Some("job"),
        None
    ))));
    assert!(!claim_awaiting_launch(Some(&pause_claim(
        P::Populating,
        Some("job"),
        None
    ))));
    // Past the mover: the deploy-or-restore empty prime and the volume
    // handover touch no repository, so they run on.
    assert!(!claim_awaiting_launch(Some(&pause_claim(
        P::Populating,
        None,
        None
    ))));
    assert!(!claim_awaiting_launch(Some(&pause_claim(
        P::Rebinding,
        None,
        None
    ))));
    // Settled phases and a phase this build cannot place are never re-gated.
    for settled in [
        P::Populated,
        P::AlreadyBound,
        P::Failed,
        P::Unknown("X".into()),
    ] {
        assert!(!claim_awaiting_launch(Some(&pause_claim(
            settled, None, None
        ))));
    }

    // The parked record names the suspension (never the not-Ready wording),
    // keeps the claim's window state as it was — a fresh claim gets no anchor,
    // so its window opens only once it can proceed — and round-trips through
    // the claim vocabulary.
    let rref = kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    let suspended = RepositoryHold::Suspended {
        rref: rref.clone(),
        base_ns: "apps".into(),
    };
    let (reason, message) = claim_repository_hold(&suspended, "data-0");
    assert_eq!(reason, ClaimReason::RepositorySuspended);
    assert!(
        message.contains("data-0") && message.contains("spec.suspend: false"),
        "{message}"
    );
}

/// #813: a populator that already filled one PVC is past the Restore-level
/// gate, so a NEW claim launched a mover against a repository that was not
/// `Ready`; the mover failed at connect and the claim went `Failed` for good.
/// A not-Ready repository now holds each unlaunched claim exactly as a
/// suspended one does, under its own reason.
#[test]
fn a_not_ready_repository_holds_a_new_claim_of_a_launched_populator() {
    use crate::io::RepositoryAvailability as A;
    let rref = kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::ClusterRepository,
        name: "nas".into(),
        namespace: None,
    };
    // Exhaustive over availability: only `Available` lets a claim launch.
    assert_eq!(
        repository_hold(A::Available, rref.clone(), "apps".into()),
        None
    );
    assert_eq!(
        repository_hold(A::Suspended, rref.clone(), "apps".into()).as_deref(),
        Some(&RepositoryHold::Suspended {
            rref: rref.clone(),
            base_ns: "apps".into()
        })
    );
    let hold = repository_hold(A::NotReady, rref.clone(), "apps".into())
        .expect("a not-Ready repository holds unlaunched claims");
    assert_eq!(
        *hold,
        RepositoryHold::NotReady {
            rref: rref.clone(),
            base_ns: "apps".into()
        }
    );

    // The parked record says what it waits for and names the claim, under the
    // not-Ready reason (never the suspension wording).
    let (reason, message) = claim_repository_hold(&hold, "data-1");
    assert_eq!(reason, ClaimReason::RepositoryNotReady);
    assert!(
        message.contains("data-1") && message.contains("`nas`") && message.contains("`Ready`"),
        "{message}"
    );
    assert!(!message.contains("suspend"), "{message}");

    // Which claims it applies to is unchanged: a sibling whose Job exists runs on.
    use kopiur_api::RestoreClaimPhase as P;
    assert!(claim_awaiting_launch(None));
    assert!(!claim_awaiting_launch(Some(&pause_claim(
        P::Populating,
        Some("job"),
        None
    ))));
}

/// #813: an outage must not spend a claim's `waitTimeout` window. Without the
/// pause, a claim parked on a not-yet-visible snapshot would have its window
/// run out during the outage and `onMissingSnapshot: Continue` would hand the
/// PVC an EMPTY volume. `settle_wait_pause` passes `paused = true` for a
/// not-Ready repository, and this is what that does to the anchors.
#[test]
fn a_repository_outage_pauses_then_resumes_the_wait_window() {
    let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().to_utc();
    let waiting: kopiur_api::RestoreStatus = serde_json::from_value(serde_json::json!({
        "claims": { "data-0": { "phase": "Pending", "waitStartedAt": "2026-12-01T00:00:00Z" } }
    }))
    .unwrap();
    // The outage begins: the window is paused.
    let pause = wait_pause_patch(Some(&waiting), true, at("2026-12-01T00:01:00Z"))
        .expect("an open window is paused when the repository goes away");
    assert_eq!(pause["waitPausedAt"], "2026-12-01T00:01:00+00:00");
    // Still out an hour later: nothing more to write.
    let paused: kopiur_api::RestoreStatus = serde_json::from_value(serde_json::json!({
        "waitPausedAt": "2026-12-01T00:01:00Z",
        "claims": { "data-0": { "phase": "Pending", "waitStartedAt": "2026-12-01T00:00:00Z" } }
    }))
    .unwrap();
    assert_eq!(
        wait_pause_patch(Some(&paused), true, at("2026-12-01T01:01:00Z")),
        None
    );
    // The repository returns: the anchor moves forward by the whole outage, so
    // the claim has exactly as much of its window left as when it began.
    let resume = wait_pause_patch(Some(&paused), false, at("2026-12-01T01:01:00Z"))
        .expect("the window resumes when the repository returns");
    assert_eq!(resume["waitPausedAt"], serde_json::Value::Null);
    assert_eq!(
        resume["claims"]["data-0"]["waitStartedAt"],
        "2026-12-01T01:00:00+00:00"
    );
}
