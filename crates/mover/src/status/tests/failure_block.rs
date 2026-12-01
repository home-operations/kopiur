//! How a failed kopia or mover run is projected into the status failure
//! block: class, retry hint, exit code and op label.

use super::*;

/// #374: a maintenance run can now fail on the repository THROTTLE, whose
/// typed cause is a `MoverError`. Both constructors must produce the same
/// `MaintenanceFailed` condition shape and carry the real class, so the
/// controller's retry hint is identical whichever step failed.
#[test]
fn both_maintenance_failure_bodies_share_one_condition_shape() {
    let kopia = KopiaError::NonZeroExit {
        args: "maintenance run".into(),
        code: Some(1),
        class: KopiaErrorClass::Locked,
        stderr_tail: "repository is locked".into(),
    };
    let from_kopia = maintenance_failed_body(&kopia);
    let from_mover = maintenance_failed_body_from_mover(&crate::error::MoverError::Kopia {
        op: crate::error::KopiaOp::ThrottleSet,
        source: KopiaError::NonZeroExit {
            args: "repository throttle set".into(),
            code: Some(1),
            class: KopiaErrorClass::Locked,
            stderr_tail: "repository is locked".into(),
        },
    });
    for body in [&from_kopia, &from_mover] {
        let cond = &body["status"]["conditions"][0];
        assert_eq!(cond["type"], kopiur_api::maintenance::LEASE_OWNED_CONDITION);
        assert_eq!(cond["status"], "False");
        assert_eq!(cond["reason"], "MaintenanceFailed");
        let msg = cond["message"].as_str().expect("message is a string");
        // The class semantics survive via the stable per-class summary (not the
        // raw `class Locked` label, which is the machine-readable retry hint the
        // controller derives separately) — an operator reads what to do.
        assert!(
            msg.contains("a repository lock is held by another writer"),
            "the condition must carry the actionable class summary: {msg}"
        );
        // ...and it is well-formed per the shared shape checker (no nested
        // `failed (class X): …` framing, no volatile stderr tail).
        assert_eq!(
            kopiur_api::message_shape_issue(msg),
            None,
            "maintenance condition message not well-formed: {msg}"
        );
    }
    // The two steps are still distinguishable in `kubectl describe`.
    assert!(
        from_kopia["status"]["conditions"][0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("maintenance run failed")),
        "the run step must be named"
    );
    assert!(
        from_mover["status"]["conditions"][0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("maintenance throttle failed")),
        "the throttle step must be named"
    );
}

#[test]
fn stats_from_create_result_uses_crd_field_names() {
    let json = r#"{
            "id":"x","source":{"host":"h","userName":"u","path":"/p"},
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z",
            "rootEntry":{"name":"p","type":"d","obj":"k1","summ":{"size":100,"files":5,"dirs":2,"numFailed":1}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let stats = stats_from_result(&r);
    assert_eq!(stats.size_bytes, Some(100));
    assert_eq!(stats.files_new, Some(5));
    // The serialized body MUST use the CRD `status.stats` field names, or the
    // API server prunes them and the stats are lost (regression guard).
    let body = serde_json::to_value(&stats).unwrap();
    assert_eq!(body["sizeBytes"], 100);
    assert_eq!(body["filesNew"], 5);
    assert!(body.get("totalBytes").is_none(), "stale field name leaked");
}

#[test]
fn timing_from_create_result_computes_duration() {
    let json = r#"{
            "id":"x","source":{"host":"h","userName":"u","path":"/p"},
            "startTime":"2026-06-02T03:13:59Z","endTime":"2026-06-02T03:14:00Z",
            "rootEntry":{"name":"p","type":"d","obj":"k1","summ":{"size":1,"files":1}}
        }"#;
    let r: SnapshotCreateResult = serde_json::from_str(json).unwrap();
    let timing = timing_from_result(&r);
    assert_eq!(timing.duration_seconds, Some(1));
}

#[test]
fn failure_block_from_nonzero_exit_retryable() {
    let err = KopiaError::NonZeroExit {
        args: "snapshot create".into(),
        code: Some(1),
        class: KopiaErrorClass::RepositoryUnavailable,
        stderr_tail: "error connecting to repository: dial tcp".into(),
    };
    let fb = failure_block_from_kopia(&err);
    assert_eq!(fb.kopia_error_class, "RepositoryUnavailable");
    assert_eq!(fb.exit_code, Some(1));
    assert_eq!(
        fb.stderr_tail.as_deref(),
        Some("error connecting to repository: dial tcp")
    );
    assert!(fb.retry_recommended);
}

#[test]
fn failure_block_from_auth_not_retryable() {
    let err = KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::AuthFailure,
        stderr_tail: "invalid repository password".into(),
    };
    let fb = failure_block_from_kopia(&err);
    assert_eq!(fb.kopia_error_class, "AuthFailure");
    assert!(!fb.retry_recommended);
}

#[test]
fn failure_block_from_spawn_error_no_exit_code() {
    let err = KopiaError::Spawn {
        binary: "kopia".into(),
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    };
    let fb = failure_block_from_kopia(&err);
    assert_eq!(fb.kopia_error_class, "Unknown");
    assert_eq!(fb.exit_code, None);
    assert_eq!(fb.stderr_tail, None);
    assert!(!fb.retry_recommended);
}

#[test]
fn failure_block_from_timeout_retryable() {
    let err = KopiaError::Timeout {
        args: "snapshot create".into(),
        seconds: 3600,
    };
    let fb = failure_block_from_kopia(&err);
    assert_eq!(fb.kopia_error_class, "RepositoryUnavailable");
    assert!(fb.retry_recommended);
}

#[test]
fn failure_block_from_mover_kopia_matches_the_kopia_error_path() {
    // The MoverError wrapper must not lose anything the bare-KopiaError
    // mapping carried: class, stderr tail, exit code, retry hint all
    // survive; only the message gains the "which op" prefix.
    use crate::error::{KopiaOp, MoverError};
    let kopia = KopiaError::NonZeroExit {
        args: "snapshot create".into(),
        code: Some(1),
        class: KopiaErrorClass::RepositoryUnavailable,
        stderr_tail: "dial tcp: connection refused".into(),
    };
    let bare = failure_block_from_kopia(&kopia);
    let wrapped = FailureBlock::from(&MoverError::Kopia {
        op: KopiaOp::SnapshotCreate,
        source: kopia,
    });
    assert_eq!(wrapped.kopia_error_class, bare.kopia_error_class);
    assert_eq!(wrapped.stderr_tail, bare.stderr_tail);
    assert_eq!(wrapped.exit_code, bare.exit_code);
    assert_eq!(wrapped.retry_recommended, bare.retry_recommended);
    assert!(wrapped.message.starts_with("snapshot create failed"));
    // The wrapper is the one place the op label is known — the bare kopia
    // path has no KopiaOp in scope, so its block carries no op.
    assert_eq!(wrapped.op.as_deref(), Some("snapshot create"));
    assert_eq!(bare.op, None);
}

#[test]
fn failure_block_op_is_the_stable_kopia_op_label() {
    // The controller's repository-shaped gate keys on the persisted op
    // label (#345): a repository-connect failure must land as EXACTLY
    // `repository connect` — the value of KopiaOp::as_str() — and its
    // serialized field name must be the CRD's `op` (a drifting name is
    // silently pruned by the API server).
    use crate::error::{KopiaOp, MoverError};
    let err = MoverError::Kopia {
        op: KopiaOp::RepositoryConnect,
        source: KopiaError::NonZeroExit {
            args: "repository connect".into(),
            code: Some(1),
            class: KopiaErrorClass::RepositoryUnavailable,
            stderr_tail: "dial tcp: connection refused".into(),
        },
    };
    let fb = FailureBlock::from(&err);
    assert_eq!(fb.op.as_deref(), Some("repository connect"));
    let body = StatusUpdate::failed_mover(&err, ts()).as_patch_body();
    assert_eq!(body["status"]["failure"]["op"], "repository connect");
}

#[test]
fn failure_block_from_non_kopia_mover_error_carries_no_op() {
    // Failures outside a kopia invocation have no op to record — the field
    // must stay absent (None serializes to nothing), never a bogus label.
    use crate::error::MoverError;
    let fb = FailureBlock::from(&MoverError::WorkSpecPathMissing);
    assert_eq!(fb.op, None);
    let body = StatusUpdate::failed_mover(&MoverError::WorkSpecPathMissing, ts()).as_patch_body();
    assert!(body["status"]["failure"].get("op").is_none());
}

#[test]
fn failure_block_from_bootstrap_failed_keeps_class_and_retry_hint() {
    use crate::error::MoverError;
    let fb = FailureBlock::from(&MoverError::BootstrapFailed {
        class: KopiaErrorClass::AuthFailure,
        message: "invalid repository password".into(),
    });
    assert_eq!(fb.kopia_error_class, "AuthFailure");
    assert!(!fb.retry_recommended);
    assert!(fb.stderr_tail.is_none());
}

#[test]
fn failure_block_from_environmental_mover_error_is_unknown_non_retryable() {
    use crate::error::MoverError;
    let fb = FailureBlock::from(&MoverError::WorkSpecPathMissing);
    assert_eq!(fb.kopia_error_class, "Unknown");
    assert!(!fb.retry_recommended);
    assert!(fb.exit_code.is_none());
    assert!(fb.message.contains("KOPIUR_WORK_SPEC_PATH"));
}
