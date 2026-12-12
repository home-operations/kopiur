use super::*;

#[test]
fn only_terminal_phases_stamp_a_completion_instant() {
    let now = Utc::now();
    let req = RunRequest {
        raw: RAW.into(),
        at: now,
    };
    for phase in [
        ReplicationManualRunPhase::Succeeded,
        ReplicationManualRunPhase::Failed,
    ] {
        let st = manual_run_status(&req, phase.clone(), now);
        assert_eq!(st.requested_at.as_deref(), Some(RAW));
        assert!(st.completed_at.is_some(), "{phase:?} is terminal");
    }
    for phase in [
        ReplicationManualRunPhase::Pending,
        ReplicationManualRunPhase::Running,
    ] {
        let st = manual_run_status(&req, phase.clone(), now);
        assert!(st.completed_at.is_none(), "{phase:?} has not completed");
        // #394: and it must SERIALIZE as an explicit null, not vanish — the
        // merge-patch only clears a previous run's stamp when the key is
        // present with a null value (the apiserver then deletes the key or
        // stores the null; either way no stale timestamp survives).
        let json = serde_json::to_value(&st).unwrap();
        assert_eq!(
            json.get("completedAt"),
            Some(&serde_json::Value::Null),
            "{phase:?} must clear a stale completedAt; got {json}"
        );
    }
}

#[test]
fn recorded_running_pins_this_request_only() {
    let req = RunRequest {
        raw: RAW.into(),
        at: Utc::now(),
    };
    assert!(recorded_running(
        Some(&status(RAW, ReplicationManualRunPhase::Running)),
        &req
    ));
    assert!(!recorded_running(
        Some(&status(RAW, ReplicationManualRunPhase::Pending)),
        &req
    ));
    assert!(!recorded_running(
        Some(&status(
            "2026-06-11T13:00:00Z",
            ReplicationManualRunPhase::Running
        )),
        &req
    ));
    assert!(!recorded_running(None, &req));
}

#[test]
fn job_annotations_carry_the_slot_and_the_trigger() {
    let at = DateTime::parse_from_rfc3339("2026-06-11T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let a = run_job_annotations("k/slot", at, ReplicationRunTrigger::Manual);
    assert_eq!(
        a.get("k/slot").map(String::as_str),
        Some("2026-06-11T12:00:00+00:00")
    );
    assert_eq!(
        a.get(RUN_TRIGGER_ANNOTATION).map(String::as_str),
        Some("manual")
    );
}

#[test]
fn run_to_count_attributes_terminal_uncounted_jobs_only() {
    // In flight: nothing to count yet.
    assert_eq!(run_to_count(&job(None, None)), None);
    // Terminal, no trigger annotation (a Job from an older kopiur, which
    // had no manual path): attributed to cron, not dropped.
    assert_eq!(
        run_to_count(&job(None, Some(("Complete", "True")))),
        Some((
            ReplicationRunTrigger::Cron,
            ReplicationRunOutcome::Succeeded
        ))
    );
    // Terminal + manual trigger.
    assert_eq!(
        run_to_count(&job(
            Some(annotated(&[(RUN_TRIGGER_ANNOTATION, "manual")])),
            Some(("Failed", "True"))
        )),
        Some((ReplicationRunTrigger::Manual, ReplicationRunOutcome::Failed))
    );
    // An unrecognized trigger value degrades to cron rather than dropping
    // the run out of the series entirely.
    assert_eq!(
        run_to_count(&job(
            Some(annotated(&[(RUN_TRIGGER_ANNOTATION, "wat")])),
            Some(("Complete", "True"))
        )),
        Some((
            ReplicationRunTrigger::Cron,
            ReplicationRunOutcome::Succeeded
        ))
    );
    // Already counted: never again, whatever else it says.
    assert_eq!(
        run_to_count(&job(
            Some(annotated(&[
                (RUN_TRIGGER_ANNOTATION, "manual"),
                (RUN_COUNTED_ANNOTATION, "succeeded")
            ])),
            Some(("Complete", "True"))
        )),
        None
    );
}

#[test]
fn suspending_mid_run_leaves_the_running_phase_standing() {
    let req = RunRequest {
        raw: RAW.into(),
        at: Utc::now(),
    };
    let now = Utc::now();

    // The Job is in flight: write NOTHING. Overwriting `Running` with
    // `Pending` would both lie and erase the only evidence a Job exists,
    // which is what `recorded_running` reads to report a lost outcome.
    assert_eq!(
        suspended_manual_run(
            &req,
            Some(&status(RAW, ReplicationManualRunPhase::Running)),
            now
        ),
        None
    );

    // Nothing launched yet — the ordinary case — records Pending.
    for before in [
        None,
        Some(status(RAW, ReplicationManualRunPhase::Pending)),
        // A terminal answer to a DIFFERENT request is not this request's
        // Job, so this request is still un-launched.
        Some(status(
            "2026-06-11T13:00:00Z",
            ReplicationManualRunPhase::Succeeded,
        )),
    ] {
        let written = suspended_manual_run(&req, before.as_ref(), now)
            .expect("an un-launched request records Pending");
        assert_eq!(written.phase, Some(ReplicationManualRunPhase::Pending));
        assert_eq!(written.requested_at.as_deref(), Some(RAW));
        assert!(
            written.completed_at.is_none(),
            "Pending has not completed: {written:?}"
        );
    }
}

#[test]
fn a_job_ttl_reaped_during_a_suspension_is_still_reported_lost() {
    // The whole point of the rule above, as a sequence:
    //   Running -> suspend (no write) -> Job TTL-reaps -> resume.
    let req = RunRequest {
        raw: RAW.into(),
        at: Utc::now(),
    };
    let running = status(RAW, ReplicationManualRunPhase::Running);

    // Suspend leaves it alone…
    assert_eq!(suspended_manual_run(&req, Some(&running), Utc::now()), None);
    // …so the request is STILL owed after the resume…
    let a = requested(RAW);
    assert!(
        manual_run_request(
            ReplicationKind::Repository,
            Some(&a),
            Some(&running),
            "ns",
            "r"
        )
        .expect("ok")
        .is_some()
    );
    // …and the reaped-Job branch still fires, so the post-resume reconcile
    // reports the lost outcome instead of silently re-running.
    assert!(recorded_running(Some(&running), &req));

    // Contrast: had the suspend written Pending, the guard would be blind
    // and the resume would spawn a SECOND run for the same request.
    let clobbered = status(RAW, ReplicationManualRunPhase::Pending);
    assert!(!recorded_running(Some(&clobbered), &req));
}

#[test]
fn the_idle_arm_reports_a_stall_over_the_ordinary_idle_line() {
    // No stall: the ordinary Ready/Idle report.
    let r = idle_report(None, None, None);
    assert_eq!(r.outcome, crate::io::ReadyOutcome::Ready);
    assert_eq!(r.reason, "Idle");
    assert!(r.message.contains("waiting for the next scheduled run"));

    // A stall from a requested run REPLACES it — one Ready writer per
    // reconcile, so the actionable half must be the one that lands.
    let stall = RunStall::new("InvalidRunRequest", "annotation ... is not RFC3339");
    let r = idle_report(Some(&stall), None, None);
    assert_eq!(r.outcome, crate::io::ReadyOutcome::Stalled);
    assert_eq!(r.reason, "InvalidRunRequest");
    assert_eq!(r.message, "annotation ... is not RFC3339");
}

#[test]
fn a_suspended_replication_reports_a_waiting_request_distinctly() {
    let (quiet_reason, quiet_msg) = suspended_report(false);
    let (pending_reason, pending_msg) = suspended_report(true);
    // Distinct reasons: the Ready patch is transition-guarded on
    // (status, reason), so a request landing on an already-suspended
    // replication must move the reason or the user never sees it.
    assert_ne!(quiet_reason, pending_reason);
    assert!(pending_msg.contains("run requested"), "{pending_msg}");
    assert!(pending_msg.contains("suspended"), "{pending_msg}");
    // …and says what unblocks it, per the what/why/fix rule.
    assert!(pending_msg.contains("resumed"), "{pending_msg}");
    assert!(!quiet_msg.contains("run requested"), "{quiet_msg}");
}

#[test]
fn job_selector_is_per_kind_and_per_cr() {
    let repo = job_selector(ReplicationKind::Repository, "offsite");
    let snap = job_selector(ReplicationKind::Snapshot, "offsite");
    assert_ne!(repo, snap, "the two kinds' Jobs must never cross-select");
    assert!(repo.contains(REPLICATION_COMPONENT), "{repo}");
    assert!(repo.ends_with("=offsite"), "{repo}");
    assert!(snap.contains(SNAPSHOT_REPLICATION_COMPONENT), "{snap}");
}
