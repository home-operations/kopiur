use super::*;

// --- effective_binding_mode: unset ⇒ Immediate (the k8s API default) ---

#[test]
fn binding_mode_defaults_to_immediate() {
    assert_eq!(effective_binding_mode(None), BindingMode::Immediate);
    assert_eq!(
        effective_binding_mode(Some("Immediate")),
        BindingMode::Immediate
    );
    assert_eq!(
        effective_binding_mode(Some("WaitForFirstConsumer")),
        BindingMode::WaitForFirstConsumer
    );
}

// --- pvc_bind_outcome: mirrors the vs_wait_outcome decision matrix ---

fn pvc_obs(phase: Option<&str>, age: Option<std::time::Duration>) -> StagedPvcObservation {
    StagedPvcObservation {
        phase: phase.map(str::to_string),
        created_at: age.map(|a| t0() - chrono::Duration::from_std(a).unwrap()),
        class_inferred: false,
    }
}

#[test]
fn bind_timeout_names_the_override_only_for_an_inferred_class() {
    let mut o = pvc_obs(Some("Pending"), Some(std::time::Duration::from_secs(600)));
    let PvcBindWait::Failed { message, .. } = bind_decide(&o, TEN_MIN) else {
        panic!("expected Failed");
    };
    assert!(!message.contains("Kopiur picked"), "{message}");
    o.class_inferred = true;
    let PvcBindWait::Failed { message, .. } = bind_decide(&o, TEN_MIN) else {
        panic!("expected Failed");
    };
    assert!(
        message.contains("Kopiur picked this StorageClass"),
        "{message}"
    );
    assert!(message.contains("different storage pool"), "{message}");
    assert!(message.ends_with("retries"), "{message}");
}

fn bind_decide(o: &StagedPvcObservation, timeout: Option<std::time::Duration>) -> PvcBindWait {
    pvc_bind_outcome(
        o,
        "selfhosted",
        "forgejo-src",
        Some("cephfs"),
        timeout,
        t0(),
    )
}

#[test]
fn bound_wins_even_past_the_deadline() {
    // Operator down while a slow bind completed: a Bound PVC is a usable stage,
    // never a terminal failure (mirrors vs_wait_outcome's ready-first rule).
    let o = pvc_obs(Some("Bound"), Some(std::time::Duration::from_secs(3600)));
    assert_eq!(bind_decide(&o, TEN_MIN), PvcBindWait::Bound);
}

#[test]
fn pending_within_deadline_waits_with_the_fixed_deadline_named() {
    let o = pvc_obs(Some("Pending"), Some(std::time::Duration::from_secs(1)));
    match bind_decide(&o, TEN_MIN) {
        PvcBindWait::Waiting(msg) => {
            assert!(msg.contains("selfhosted/forgejo-src"), "{msg}");
            assert!(msg.contains("StorageClass `cephfs`"), "{msg}");
            assert!(
                msg.contains("staging fails at 2026-07-04T18:39:59Z"),
                "deterministic deadline (no now()) so status doesn't churn: {msg}"
            );
        }
        other => panic!("a fresh Pending PVC must be Waiting, got {other:?}"),
    }
}

#[test]
fn pending_past_deadline_fails_with_the_knob_and_the_shallow_clone_fix() {
    // THE forgejo/CephFS scenario: an 8.5-minute full subvolume clone with a
    // bounded budget must become an actionable terminal failure — not a
    // MoverPodWedged that deletes the VolumeSnapshot mid-restore.
    let o = pvc_obs(Some("Pending"), Some(std::time::Duration::from_secs(600)));
    match bind_decide(&o, TEN_MIN) {
        PvcBindWait::Failed { reason, message } => {
            assert_eq!(reason, REASON_STAGED_PVC_BIND_TIMEOUT);
            assert!(message.contains("within 10m"), "{message}");
            assert!(message.contains("spec.staging.timeout"), "{message}");
            assert!(
                message.contains("backingSnapshot") && message.contains("storageClassName"),
                "the CephFS shallow-clone fix must be named: {message}"
            );
            assert!(
                message.contains("next scheduled run (or a new Snapshot) retries"),
                "{message}"
            );
        }
        other => panic!("expected Failed at the deadline, got {other:?}"),
    }
    // One second earlier: still waiting.
    let o = pvc_obs(Some("Pending"), Some(std::time::Duration::from_secs(599)));
    assert!(matches!(bind_decide(&o, TEN_MIN), PvcBindWait::Waiting(_)));
}

#[test]
fn lost_pvc_is_terminal_immediately() {
    // No point waiting out the deadline: the bound PV vanished, the stage can
    // never recover.
    let o = pvc_obs(Some("Lost"), Some(std::time::Duration::from_secs(1)));
    match bind_decide(&o, TEN_MIN) {
        PvcBindWait::Failed { reason, message } => {
            assert_eq!(reason, REASON_STAGED_PVC_LOST);
            assert!(message.contains("Lost"), "{message}");
        }
        other => panic!("Lost must be terminal on sight, got {other:?}"),
    }
}

#[test]
fn missing_creation_timestamp_and_zero_timeout_never_expire() {
    // Just-created / not-yet-persisted read: no anchor, not expired.
    let o = pvc_obs(Some("Pending"), None);
    assert!(matches!(bind_decide(&o, TEN_MIN), PvcBindWait::Waiting(_)));
    // spec.staging.timeout: 0 → indefinite, message says so.
    let o = pvc_obs(
        Some("Pending"),
        Some(std::time::Duration::from_secs(86_400)),
    );
    match bind_decide(&o, None) {
        PvcBindWait::Waiting(msg) => {
            assert!(msg.contains("waiting indefinitely"), "{msg}");
        }
        other => panic!("no timeout must wait forever, got {other:?}"),
    }
}

#[test]
fn bind_message_without_a_known_class_stays_readable() {
    let o = pvc_obs(Some("Pending"), Some(std::time::Duration::from_secs(1)));
    match pvc_bind_outcome(&o, "ns", "db-src", None, TEN_MIN, t0()) {
        PvcBindWait::Waiting(msg) => {
            assert!(msg.contains("its StorageClass"), "{msg}");
        }
        other => panic!("expected Waiting, got {other:?}"),
    }
}

// --- staged_pvc_observation extraction ---

#[test]
fn staged_pvc_observation_reads_phase_and_creation() {
    use k8s_openapi::api::core::v1::PersistentVolumeClaimStatus;
    let pvc = PersistentVolumeClaim {
        status: Some(PersistentVolumeClaimStatus {
            phase: Some("Pending".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let obs = staged_pvc_observation(&pvc);
    assert_eq!(obs.phase.as_deref(), Some("Pending"));
    // No creationTimestamp on a fresh object → no deadline anchor.
    assert_eq!(obs.created_at, None);
}
