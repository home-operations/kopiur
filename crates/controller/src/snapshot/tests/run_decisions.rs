use super::*;

#[test]
fn terminal_steady_requeue_is_bounded_reconcile_qps_relief() {
    // Issue #249: terminal Snapshots re-reconcile on this interval for their whole
    // retention window, so it must stay well above the old 600s (QPS relief) but
    // under an hour (a terminal CR still self-checks a couple of times per hour).
    let secs = TERMINAL_SNAPSHOT_STEADY_REQUEUE.as_secs();
    assert!(
        (30 * 60..=60 * 60).contains(&secs),
        "terminal requeue {secs}s must be 30–60 min (was 600s before #249)"
    );
}

// --- §11 ReadOnly gate: ReadOnly refuses backups; restores allowed elsewhere ---

#[test]
fn readonly_repository_refuses_backup_writes() {
    use kopiur_api::common::RepositoryMode;
    // The pure gate the reconciler branches on.
    assert!(!RepositoryMode::ReadOnly.allows_writes());
    assert!(RepositoryMode::ReadWrite.allows_writes());
    // The refusal message names the repo, the mode, and how to fix.
    let msg = readonly_backup_message("nas");
    assert!(msg.contains("nas"));
    assert!(msg.contains("ReadOnly"));
    assert!(msg.contains("ReadWrite"));
}

// --- Readiness gate: a not-Ready repository holds the backup in Pending ---

#[test]
fn not_ready_repository_holds_backup_pending() {
    use crate::consts::REPOSITORY_NOT_READY_REASON;
    use kopiur_api::common::PhaseLabel;
    use kopiur_api::snapshot::SnapshotPhase;

    // Pending is Reconciling (not Stalled), so the backup resumes on reconnect.
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Pending),
        io::ReadyOutcome::Reconciling
    );
    assert_eq!(SnapshotPhase::Pending.label(), "Pending");
    // The hold message names the repo; it's a wait, not a refusal.
    let msg = repository_not_ready_message("nas");
    assert!(msg.contains("nas"));
    assert!(msg.contains("Ready"));
    assert!(!msg.contains("refusing"));
    assert_eq!(REPOSITORY_NOT_READY_REASON, "RepositoryNotReady");
}

// --- §13(c) pin decision (pure: spec.pin vs observed → pin/unpin/noop) ---

#[test]
fn pin_decision_covers_every_case() {
    // Desired pinned, never reconciled → apply the pin.
    assert_eq!(pin_decision(true, None), PinAction::Pin);
    // Desired pinned, observed unpinned → apply.
    assert_eq!(pin_decision(true, Some(false)), PinAction::Pin);
    // Desired pinned, already pinned → no-op (never issue a redundant pin).
    assert_eq!(pin_decision(true, Some(true)), PinAction::NoOp);
    // Desired unpinned, currently pinned → remove.
    assert_eq!(pin_decision(false, Some(true)), PinAction::Unpin);
    // Desired unpinned, never pinned / observed unpinned → no-op.
    assert_eq!(pin_decision(false, None), PinAction::NoOp);
    assert_eq!(pin_decision(false, Some(false)), PinAction::NoOp);
}

// --- one-shot run decision: terminal phases never mint another mover Job ---
// Regression guard for the TTL-reap loop: every Snapshot in a live cluster
// re-ran its backup each `ttlSecondsAfterFinished` because the reconciler
// keyed "work is done" on the (self-reaping) Job's existence, not the phase.

#[test]
fn run_decision_covers_every_phase() {
    use kopiur_api::snapshot::SnapshotPhase;
    // Not started / in flight → drive the Job.
    assert_eq!(run_decision(None), RunDecision::Run);
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Pending)),
        RunDecision::Run
    );
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Running)),
        RunDecision::Run
    );
    // Succeeded → steady state (pin/staged only); NEVER a new mover Job.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Succeeded)),
        RunDecision::SucceededSteadyState
    );
    // Failed → terminal until the spec changes; no TTL-driven retry loop.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Failed)),
        RunDecision::TerminalFailed
    );
    // Phases owned by earlier gates → wait, don't act on a desynced view.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Deleting)),
        RunDecision::Wait
    );
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Discovered)),
        RunDecision::Wait
    );
    // Unchanged → terminal steady state, same as Succeeded: the mover ran and
    // no further Job may launch. The two differ in what they OWN, which the
    // steady-state arm decides — not here. Crucially it must NOT be `Run`, or a
    // deduped Snapshot would mint a fresh mover Job on every reconcile.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Unchanged)),
        RunDecision::SucceededSteadyState
    );
    // A phase written by a NEWER operator: hold. Launching a Job could duplicate
    // work that phase already represents; calling it terminal would strand a run
    // this build simply cannot read.
    assert_eq!(
        run_decision(Some(&SnapshotPhase::Unknown("Quiescing".into()))),
        RunDecision::Wait
    );
}

#[test]
fn unchanged_is_ready_not_stalled() {
    use crate::io::ReadyOutcome;
    use crate::snapshot::plan::snapshot_ready_outcome;
    use kopiur_api::snapshot::SnapshotPhase;
    // The source IS protected — by the previous snapshot. Anything but Ready
    // would fail `kubectl wait --for=condition=Ready` and every Flux/Argo health
    // check on a perfectly healthy dedupe (#351).
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Unchanged),
        ReadyOutcome::Ready
    );
}

#[test]
fn should_run_preflight_only_at_first_launch() {
    use kopiur_api::snapshot::SnapshotPhase;
    // First launch: gate runs.
    assert!(should_run_preflight(None));
    assert!(should_run_preflight(Some(&SnapshotPhase::Pending)));
    // A Running snapshot whose Job vanished resumes — preflight must NOT re-gate it.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Running)));
    // Terminal/other phases never reach the gate, but be explicit.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Succeeded)));
    assert!(!should_run_preflight(Some(&SnapshotPhase::Failed)));
    // Not knowably "at first launch": never re-open the gate on a phase this
    // build cannot place in the lifecycle.
    assert!(!should_run_preflight(Some(&SnapshotPhase::Unknown(
        "Quiescing".into()
    ))));
}

#[test]
fn preflight_expired_anchors_on_since_and_honors_indefinite() {
    use chrono::{DateTime, Duration as ChronoDuration};
    use std::time::Duration;
    let t0 = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let since = t0.to_rfc3339();
    let timeout = Some(Duration::from_secs(600));
    // Not yet elapsed.
    assert!(!preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(300)
    ));
    // Exactly/over the deadline → expired.
    assert!(preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(600)
    ));
    assert!(preflight_expired(
        Some(&since),
        timeout,
        t0 + ChronoDuration::seconds(9000)
    ));
    // No anchor yet (failure just started) → never expired.
    assert!(!preflight_expired(
        None,
        timeout,
        t0 + ChronoDuration::seconds(9000)
    ));
    // Indefinite (timeout None, e.g. spec `timeout: 0`) → never expired.
    assert!(!preflight_expired(
        Some(&since),
        None,
        t0 + ChronoDuration::seconds(9_000_000)
    ));
}

// --- §2 phase → Ready mapping ---

#[test]
fn snapshot_ready_outcome_maps_every_phase() {
    use kopiur_api::snapshot::SnapshotPhase;
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Succeeded),
        io::ReadyOutcome::Ready
    );
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Discovered),
        io::ReadyOutcome::Ready
    );
    assert_eq!(
        snapshot_ready_outcome(&SnapshotPhase::Failed),
        io::ReadyOutcome::Stalled
    );
    for p in [
        SnapshotPhase::Pending,
        SnapshotPhase::Running,
        SnapshotPhase::Deleting,
        // Never Ready, never Stalled — `kubectl wait` keeps waiting.
        SnapshotPhase::Unknown("Quiescing".into()),
    ] {
        assert_eq!(snapshot_ready_outcome(&p), io::ReadyOutcome::Reconciling);
    }
}

#[test]
fn policy_args_for_threads_flattened_knobs() {
    // §13(b)/§13(f) end-to-end at the controller seam: the SnapshotPolicy policy
    // knobs become non-empty work-spec policy args.
    use kopiur_api::snapshot_policy::{Compression, ErrorHandling};
    let mut sp = sample_policy();
    sp.spec.compression = Some(Compression {
        compressor: Some("zstd".into()),
        never_compress: vec![],
    });
    sp.spec.error_handling = Some(ErrorHandling {
        ignore_file_errors: true,
        ..Default::default()
    });
    let p = policy_args_for(&sp);
    assert!(!p.is_empty());
    assert_eq!(p.compression.as_deref(), Some("zstd"));
    assert_eq!(p.ignore_file_errors, Some(true));
}
